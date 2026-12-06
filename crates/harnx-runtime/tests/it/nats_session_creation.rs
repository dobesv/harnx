use crate::common::spawn_nats_server;
use anyhow::Result;
use async_nats::jetstream::{self, context::GetStreamErrorKind, stream::Config as StreamConfig};
use futures_util::TryStreamExt;
use harnx_core::{
    message::{MessageContent, MessageRole},
    require_nextest,
    session::SessionLogEntry,
};
use harnx_runtime::{
    nats_session_log::{stream_name_for_session, NatsSessionLog},
    nats_session_metadata::{SessionMetadataStore, SESSION_METADATA_BUCKET},
    utils::create_abort_signal,
    NatsSession, NatsSessionConfig, SessionActivationRoute, SessionInitializer,
};

fn config(id: &str) -> NatsSessionConfig {
    NatsSessionConfig {
        cluster: "test".into(),
        initializer: SessionInitializer::named("test-agent", Default::default()),
        session_id: Some(id.into()),
        activation_route: SessionActivationRoute::ClusterShared,
    }
}

fn entry(id: &str) -> SessionLogEntry {
    SessionLogEntry::Message {
        id: Some(id.into()),
        role: MessageRole::User,
        content: MessageContent::Text(id.into()),
        timestamp: None,
        fence_token: None,
    }
}

async fn assert_no_stream(jetstream: &jetstream::Context, key: &str) -> Result<()> {
    let name = stream_name_for_session(key);
    let error = match jetstream.get_stream(&name).await {
        Ok(_) => panic!("session stream '{name}' exists without a metadata reservation"),
        Err(error) => error,
    };
    match error.kind() {
        GetStreamErrorKind::JetStream(error) => {
            assert_eq!(error.kind(), jetstream::ErrorCode::STREAM_NOT_FOUND);
        }
        kind => panic!("expected STREAM_NOT_FOUND, got {kind:?}"),
    }
    Ok(())
}

async fn reject_metadata_writes(jetstream: &jetstream::Context) -> Result<StreamConfig> {
    let stream = jetstream
        .get_stream(format!("KV_{SESSION_METADATA_BUCKET}"))
        .await?;
    let original = stream.cached_info().config.clone();
    let mut rejecting = original.clone();
    // Reject the actual KV publish, after transcript inspection and metadata
    // validation. Unlike sealing the stream, this can be undone for a retry.
    rejecting.max_message_size = 1;
    jetstream.update_stream(rejecting).await?;
    Ok(original)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn explicit_session_metadata_write_failure_does_not_create_a_stream() -> Result<()> {
    require_nextest();
    let Some(server) = spawn_nats_server().await? else {
        return Ok(());
    };
    let client = async_nats::connect(server.url()).await?;
    let jetstream = jetstream::new(client.clone());
    let store = SessionMetadataStore::ensure(&jetstream, 1).await?;
    let config = config("explicit-new-session");
    let key = config.initializer.session_key("explicit-new-session");
    let original = reject_metadata_writes(&jetstream).await?;

    let result = NatsSession::new(
        config.clone(),
        client.clone(),
        jetstream.clone(),
        create_abort_signal(),
    )
    .await;
    let error = result.err().expect("KV must reject metadata creation");
    assert!(
        format!("{error:#}").contains("Failed to create session metadata"),
        "{error:#}"
    );
    assert!(store.get(&key).await?.is_none());
    assert_no_stream(&jetstream, &key).await?;

    jetstream.update_stream(original).await?;
    let session =
        NatsSession::new(config, client, jetstream.clone(), create_abort_signal()).await?;
    assert!(store.get(session.storage_key()).await?.is_some());
    let stream = jetstream.get_stream(stream_name_for_session(&key)).await?;
    assert_eq!(stream.cached_info().state.messages, 0);
    assert_eq!(stream.cached_info().config.num_replicas, 1);
    NatsSessionLog::new_with_replicas(jetstream.clone(), session.storage_key(), 1)
        .append_event_async(&entry("first-prompt"))
        .await?;
    assert_eq!(
        jetstream
            .get_stream(stream_name_for_session(&key))
            .await?
            .cached_info()
            .state
            .messages,
        1
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn empty_legacy_stream_survives_metadata_write_failure_and_retry() -> Result<()> {
    require_nextest();
    let Some(server) = spawn_nats_server().await? else {
        return Ok(());
    };
    let client = async_nats::connect(server.url()).await?;
    let jetstream = jetstream::new(client.clone());
    let store = SessionMetadataStore::ensure(&jetstream, 1).await?;
    let config = config("empty-legacy-session");
    let key = config.initializer.session_key("empty-legacy-session");
    NatsSessionLog::new_with_replicas(jetstream.clone(), &key, 1)
        .load_events_async()
        .await?;
    let name = stream_name_for_session(&key);
    let before = jetstream.get_stream(&name).await?.cached_info().clone();
    let original = reject_metadata_writes(&jetstream).await?;

    let result = NatsSession::new(
        config.clone(),
        client.clone(),
        jetstream.clone(),
        create_abort_signal(),
    )
    .await;
    let error = result.err().expect("KV must reject metadata creation");
    assert!(
        format!("{error:#}").contains("Failed to create session metadata"),
        "{error:#}"
    );
    assert!(store.get(&key).await?.is_none());
    let after = jetstream.get_stream(&name).await?.cached_info().clone();
    assert_eq!(before.config, after.config);
    assert_eq!(before.created, after.created);
    assert_eq!(before.state, after.state);

    jetstream.update_stream(original).await?;
    let session =
        NatsSession::new(config, client, jetstream.clone(), create_abort_signal()).await?;
    assert!(store.get(session.storage_key()).await?.is_some());
    let reopened = jetstream.get_stream(&name).await?.cached_info().clone();
    assert_eq!(before.config, reopened.config);
    assert_eq!(before.created, reopened.created);
    assert_eq!(before.state, reopened.state);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_explicit_creators_share_one_metadata_record_and_stream() -> Result<()> {
    require_nextest();
    let Some(server) = spawn_nats_server().await? else {
        return Ok(());
    };
    let client = async_nats::connect(server.url()).await?;
    let jetstream = jetstream::new(client.clone());
    let store = SessionMetadataStore::ensure(&jetstream, 1).await?;
    let create_and_append = |prompt: &'static str| {
        let client = client.clone();
        let jetstream = jetstream.clone();
        async move {
            let session = NatsSession::new(
                config("racing-explicit-session"),
                client,
                jetstream.clone(),
                create_abort_signal(),
            )
            .await?;
            NatsSessionLog::new_with_replicas(jetstream, session.storage_key(), 1)
                .append_event_async(&entry(prompt))
                .await?;
            Ok::<_, anyhow::Error>(session)
        }
    };
    let (first, second) = tokio::join!(create_and_append("first"), create_and_append("second"));
    let (first, second) = (first?, second?);
    assert_eq!(first.storage_key(), second.storage_key());
    let records = store.list().await?;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].metadata.storage_key(), first.storage_key());
    let names: Vec<_> = jetstream.stream_names().try_collect().await?;
    let session_streams: Vec<_> = names
        .into_iter()
        .filter(|name| name.starts_with("SESSION_"))
        .collect();
    assert_eq!(
        session_streams,
        vec![stream_name_for_session(first.storage_key())]
    );
    assert_eq!(
        NatsSessionLog::new(jetstream, first.storage_key())
            .load_events_async()
            .await?
            .len(),
        2
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reserved_session_carries_its_creation_patch_in_the_first_metadata_write() -> Result<()> {
    require_nextest();
    let Some(server) = spawn_nats_server().await? else {
        return Ok(());
    };
    let client = async_nats::connect(server.url()).await?;
    let jetstream = jetstream::new(client);
    let store = SessionMetadataStore::ensure(&jetstream, 1).await?;
    let patch: harnx_runtime::nats_session_metadata::SessionMetadataPatch =
        serde_json::from_value(serde_json::json!({
            "title": {"value": "  Batch run  ", "manual": true},
            "variables": {"batch": "nightly"},
            "overrides": {"model": "test:reserved-model"}
        }))?;
    let initializer =
        SessionInitializer::named("test-agent", Default::default()).with_metadata_patch(patch);

    let session_id =
        harnx_runtime::utils::session_name::reserve_short_session_id(&store, &initializer).await?;

    let key = initializer.session_key(&session_id);
    let record = store
        .get(&key)
        .await?
        .expect("reservation creates canonical metadata");
    // The patch must live in the very first KV create. JetStream KV
    // revisions are stream-global sequence numbers, and this fixture's
    // bucket is empty, so the reserved metadata is revision 1. Reservation
    // then writes the reserved activity record (revision 2), so a
    // reserve-then-PATCH implementation would first reach the patch at
    // revision 3.
    assert_eq!(record.revision, 1);
    assert_eq!(record.metadata.title.value.as_deref(), Some("Batch run"));
    assert!(record.metadata.title.manual);
    assert_eq!(
        record.metadata.variables.get("batch").map(String::as_str),
        Some("nightly")
    );
    assert_eq!(
        record.metadata.overrides.model.as_deref(),
        Some("test:reserved-model")
    );
    Ok(())
}

/// Each case uses an empty bucket: KV revisions are stream-global, so only
/// that fixture proves the state landed in the initial create, not a repair.
async fn assert_experiment_first_write(
    state: Option<harnx_runtime::nats_session_metadata::ExperimentState>,
    generated: bool,
) -> Result<()> {
    use anyhow::Context;
    use harnx_runtime::nats_session_metadata::{experiment_state, ExperimentState};
    let server = spawn_nats_server()
        .await?
        .context("nats-server required for experiment creation regression")?;
    let client = async_nats::connect(server.url()).await?;
    let jetstream = jetstream::new(client.clone());
    let store = SessionMetadataStore::ensure(&jetstream, 1).await?;
    let mut config = config("experiment-first-write");
    if let Some(state) = &state {
        config.initializer = config.initializer.with_experiment_state(state.clone())?;
    }
    let session_id = if generated {
        harnx_runtime::utils::session_name::reserve_short_session_id(&store, &config.initializer)
            .await?
    } else {
        "experiment-first-write".into()
    };
    config.session_id = Some(session_id.clone());
    let session = NatsSession::new(
        config.clone(),
        client.clone(),
        jetstream.clone(),
        create_abort_signal(),
    )
    .await?;
    let record = store
        .get(session.storage_key())
        .await?
        .context("created metadata")?;
    assert_eq!(record.revision, 1);
    assert_eq!(
        experiment_state(&record.metadata)?,
        Some(state.unwrap_or(ExperimentState::Pending))
    );
    // Reopening with a different initializer cannot reset a stored terminal state.
    config.initializer = SessionInitializer::named("test-agent", Default::default());
    NatsSession::new(config, client, jetstream, create_abort_signal()).await?;
    let reopened = store.get(session.storage_key()).await?.unwrap();
    assert_eq!(reopened.revision, record.revision);
    assert_eq!(reopened.metadata, record.metadata);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn experiment_roots_and_supplied_children_have_state_at_revision_one() -> Result<()> {
    require_nextest();
    use harnx_runtime::nats_session_metadata::{ExperimentArm, ExperimentState};
    for generated in [false, true] {
        for state in [
            None,
            Some(ExperimentState::None),
            Some(ExperimentState::Assigned {
                label: "trial".into(),
                arm: ExperimentArm::Baseline,
            }),
            Some(ExperimentState::Assigned {
                label: "trial".into(),
                arm: ExperimentArm::Variant,
            }),
        ] {
            assert_experiment_first_write(state, generated).await?;
        }
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn experiment_legacy_forgery_stays_user_owned_on_resume() -> Result<()> {
    use anyhow::Context;
    use harnx_runtime::nats_session_metadata::{
        experiment_state, SessionMetadata, SessionPropertiesUpdate, EXPERIMENT_PROPERTY,
        SESSION_PROPERTIES_NAMESPACE,
    };
    use serde_json::json;
    require_nextest();
    let server = spawn_nats_server()
        .await?
        .context("nats-server required for experiment legacy regression")?;
    let client = async_nats::connect(server.url()).await?;
    let jetstream = jetstream::new(client.clone());
    let store = SessionMetadataStore::ensure(&jetstream, 1).await?;
    for (index, forged) in [
        json!("old user text"),
        json!({"arbitrary": [1]}),
        json!({"state": "assigned", "label": "trial", "arm": "variant"}),
    ]
    .into_iter()
    .enumerate()
    {
        let config = config(&format!("legacy-experiment-{index}"));
        let id = config.session_id.as_deref().unwrap();
        let mut metadata = SessionMetadata::new(id, config.initializer.clone());
        metadata.extensions.insert(
            SESSION_PROPERTIES_NAMESPACE.into(),
            json!({"experiment": {"value": "old custom text", "inherit": true}}),
        );
        metadata
            .extensions
            .insert("dev.harnx.experiment".into(), forged.clone());
        store.create(&metadata).await?;
        let key = metadata.storage_key();
        let before = store.get(&key).await?.unwrap();
        NatsSession::new(
            config,
            client.clone(),
            jetstream.clone(),
            create_abort_signal(),
        )
        .await?;
        let after = store.get(&key).await?.unwrap();
        assert_eq!(before.revision, after.revision);
        assert_eq!(before.metadata, after.metadata);
        assert_eq!(experiment_state(&after.metadata)?, None);
        assert!(after.metadata.extensions[SESSION_PROPERTIES_NAMESPACE]
            .get(EXPERIMENT_PROPERTY)
            .is_none());
        let update: SessionPropertiesUpdate =
            serde_json::from_value(json!({"set": [{"name": "git_branch", "value": "main"}]}))?;
        let updated = store.update_session_properties(&key, &update, None).await?;
        assert_eq!(experiment_state(&updated.metadata)?, None);
        assert_eq!(updated.metadata.extensions["dev.harnx.experiment"], forged);
        assert_eq!(
            updated.metadata.extensions[SESSION_PROPERTIES_NAMESPACE]["experiment"]["value"],
            "old custom text"
        );
        // This namespace is still public data, including assignment-shaped values.
        store
            .replace_extension(&key, "dev.harnx.experiment", forged.clone())
            .await?;
        assert_eq!(
            experiment_state(&store.get(&key).await?.unwrap().metadata)?,
            None
        );
    }
    Ok(())
}
