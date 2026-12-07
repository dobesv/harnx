//! Opening a session by an explicit id makes its log exist, and for a cohort
//! session that means the shared cohort stream, never a stream of its own.

use super::{require_nextest, spawn_nats_server, storage_key};
use anyhow::{Context, Result};
use harnx_core::{
    message::{MessageContent, MessageRole},
    session::SessionLogEntry,
};
use harnx_runtime::{
    nats_session_log::{stream_name_for_session, NatsSessionLog},
    nats_session_metadata::{session_log_location, SessionMetadataStore},
    session_log_layout::SessionLogLayout,
    NatsSession, NatsSessionConfig, SessionActivationRoute, SessionInitializer,
};
use uuid::Uuid;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_explicit_cohort_session_opens_with_its_cohort_stream() -> Result<()> {
    require_nextest();
    let Some(server) = spawn_nats_server().await? else {
        return Ok(());
    };
    let client = async_nats::connect(server.url()).await?;
    let jetstream = async_nats::jetstream::new(client.clone());
    let session_id = format!("cohort-{}", Uuid::new_v4());
    let config = NatsSessionConfig {
        cluster: "test".to_string(),
        initializer: SessionInitializer::named("test-agent", Default::default())
            .with_log_layout(SessionLogLayout::Cohort)?,
        session_id: Some(session_id.clone()),
        activation_route: SessionActivationRoute::ClusterShared,
    };
    // Goes through `new_with_resolved_options`, which opens the transcript
    // of a session named by an explicit id.
    NatsSession::new(
        config,
        client,
        jetstream.clone(),
        harnx_runtime::utils::create_abort_signal(),
    )
    .await?;

    let key = storage_key(&session_id);
    let metadata = SessionMetadataStore::ensure(&jetstream, 1)
        .await?
        .get(&key)
        .await?
        .context("the session's record was created")?
        .metadata;
    let location = session_log_location(&metadata)?.context("the record names a cohort log")?;
    assert!(jetstream.get_stream(&location.stream).await.is_ok());
    assert!(jetstream
        .get_stream(stream_name_for_session(&key))
        .await
        .is_err());

    let entry = SessionLogEntry::Message {
        id: Some("first".to_string()),
        role: MessageRole::User,
        content: MessageContent::Text("hello".to_string()),
        timestamp: None,
        fence_token: None,
    };
    assert_eq!(
        NatsSessionLog::new(jetstream, &key)
            .append_event_async(&entry)
            .await?,
        1
    );
    Ok(())
}
