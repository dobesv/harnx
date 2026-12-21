//! Where a test session's log lives. A new session's log goes in a shared
//! cohort stream; tests of behaviour only a session's own stream has create
//! a legacy session explicitly.

use anyhow::Result;
use harnx_runtime::{
    config::{Config, LOCAL_CLUSTER_KEY},
    nats_event_sink::JetstreamContext,
    nats_session_metadata::{
        session_log_location, SessionInitializer, SessionMetadata, SessionMetadataStore,
    },
    session_log_layout::{CohortLocation, SessionLogLayout},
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
