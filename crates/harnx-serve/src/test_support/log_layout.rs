//! Where a test session's log lives. A new session's log goes in a shared
//! cohort stream; tests of behaviour only a session's own stream has create
//! a legacy session explicitly.

use anyhow::{bail, Result};
use async_nats::jetstream::{
    context::GetStreamErrorKind, stream::LastRawMessageErrorKind, ErrorCode,
};
use futures_util::TryStreamExt;
use harnx_runtime::{
    config::{Config, LOCAL_CLUSTER_KEY},
    nats_event_sink::JetstreamContext,
    nats_session_log::stream_name_for_session,
    nats_session_metadata::{
        session_log_location, SessionInitializer, SessionMetadata, SessionMetadataStore,
    },
    session_log_layout::{CohortLocation, CohortStream, SessionLogLayout},
};

/// Create `agent`'s session `session` on the legacy layout, with no
/// entries, and return the local JetStream context. For tests of what only
/// a session's own `SESSION_<hash>` stream allows, such as deleting one
/// message or deleting the stream under an unchanged record. The caller
/// must already have checked `ensure_test_nats`. Fails when the session
/// already has a record, which may name the other layout.
// qual:test_helper
pub async fn create_legacy_session(
    config: &Config,
    agent: &str,
    session: &str,
) -> Result<JetstreamContext> {
    let mut scoped = config.clone();
    scoped.use_agent_by_name(agent)?;
    let initializer =
        SessionInitializer::from_config(&scoped)?.with_log_layout(SessionLogLayout::Legacy)?;
    let js = config.nats_jetstream(LOCAL_CLUSTER_KEY).await?;
    SessionMetadataStore::ensure(&js, 1)
        .await?
        .create(&SessionMetadata::new(session, initializer))
        .await?
        .ok_or_else(|| {
            anyhow::anyhow!(
                "session '{session}' of agent '{agent}' already has a record, so it can't be \
                 created on the legacy layout"
            )
        })?;
    Ok(js)
}

/// Where `storage_key`'s log lives, as its metadata record says: its place in
/// a shared cohort stream, or `None` for a session on the legacy layout,
/// whose log is the session's own `SESSION_<hash>` stream.
// qual:test_helper
pub async fn recorded_log_location(
    js: &JetstreamContext,
    storage_key: &str,
) -> Result<Option<CohortLocation>> {
    let record = SessionMetadataStore::ensure(js, 1)
        .await?
        .get(storage_key)
        .await?
        .ok_or_else(|| anyhow::anyhow!("no session metadata for '{storage_key}'"))?;
    session_log_location(&record.metadata)
}

/// Fail unless the broker holds no transcript for `storage_key` in either
/// layout: no `SESSION_<hash>` stream of its own, and no entry under any
/// incarnation of it in any cohort stream. It searches the streams rather
/// than following the metadata record, so it also finds entries that no
/// record names.
///
/// Only the broker saying that the stream or message is not found counts as
/// absence. A lookup that fails any other way is an error, so a slow or
/// unreachable broker can't pass for a missing transcript.
// qual:test_helper
pub async fn assert_no_transcript(js: &JetstreamContext, storage_key: &str) -> Result<()> {
    let own_stream = stream_name_for_session(storage_key);
    match js.get_stream(&own_stream).await {
        Ok(_) => bail!("'{storage_key}' has a transcript in stream '{own_stream}'"),
        Err(error) => match error.kind() {
            GetStreamErrorKind::JetStream(api)
                if api.error_code() == ErrorCode::STREAM_NOT_FOUND => {}
            _ => return Err(error.into()),
        },
    }
    let names: Vec<String> = js.stream_names().try_collect().await?;
    for cohort in names.iter().filter_map(|name| CohortStream::parse(name)) {
        // `<cohort>.*.*.*` is every entry of every session in the stream;
        // fix the first of those three tokens to this session's key.
        let subjects = cohort.subjects();
        let Some(root) = subjects.strip_suffix(".*.*.*") else {
            bail!("unexpected cohort stream subjects '{subjects}'");
        };
        let stream = js.get_stream(&cohort.name).await?;
        match stream
            .get_last_raw_message_by_subject(&format!("{root}.{storage_key}.*.*"))
            .await
        {
            Ok(entry) => bail!(
                "'{storage_key}' has a transcript entry '{}' in stream '{}'",
                entry.subject,
                cohort.name
            ),
            Err(error) if error.kind() == LastRawMessageErrorKind::NoMessageFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}
