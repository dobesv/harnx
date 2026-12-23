//! The serve-only open, [`NatsSession::from_global_config_observed`], claims
//! a record without decoding the transcript: it asks only whether the
//! session's own stream holds a message.

use super::*;
use harnx_runtime::config::{Config, ConfigLock, NatsRouting, NatsServerConfig};
use std::sync::Arc;

/// Open the session by its explicit id as `harnx serve` does.
// qual:test_helper
async fn open_observed(fixture: &ClaimFixture, initializer: SessionInitializer) -> Result<()> {
    let config = Config {
        nats_servers: vec![NatsServerConfig {
            user_id: None,
            name: "local".to_string(),
            url: fixture._server.url().to_string(),
            token: None,
            user: None,
            password: None,
            replicas: Some(1),
            tls: None,
            tls_cert: None,
            tls_key: None,
            tls_ca: None,
            ignore_discovered_servers: None,
            agents: vec![],
        }],
        nats_routing: NatsRouting::Cluster("local".into()),
        ..Default::default()
    };
    let session_config = NatsSessionConfig {
        cluster: "local".to_string(),
        initializer,
        session_id: Some(SESSION_ID.to_string()),
        activation_route: SessionActivationRoute::ClusterShared,
    };
    NatsSession::from_global_config_observed(
        session_config,
        &Arc::new(ConfigLock::new(config)),
        harnx_runtime::utils::create_abort_signal(),
    )
    .await
    .map(drop)
}

#[tokio::test]
async fn an_observed_cohort_open_creates_the_record_and_its_cohort_stream() -> Result<()> {
    let Some(fixture) = ClaimFixture::start(None).await? else {
        return Ok(());
    };
    open_observed(&fixture, cohort_initializer("test-agent")?).await?;

    let record = fixture
        .store
        .get(&fixture.key)
        .await?
        .context("the claim created a record")?;
    let location =
        session_log_location(&record.metadata)?.context("the record names a cohort log")?;
    assert_eq!(cohort_stream_names(&fixture.js).await?, [location.stream]);
    fixture.assert_stream_missing().await?;
    let log = NatsSessionLog::new_with_replicas(fixture.store.jetstream().clone(), &fixture.key, 1);
    assert_eq!(log.append_event_async(&first_entry()).await?, 1);
    fixture.assert_stream_missing().await
}

/// Unlike the claim that refuses any stream of the key's own, the observed
/// probe adopts an empty one, and the session becomes legacy.
#[tokio::test]
async fn an_observed_cohort_open_adopts_an_empty_session_stream_as_legacy() -> Result<()> {
    let Some(fixture) = ClaimFixture::start(None).await? else {
        return Ok(());
    };
    fixture.seed_empty_stream().await?;
    open_observed(&fixture, cohort_initializer("test-agent")?).await?;

    let record = fixture
        .store
        .get(&fixture.key)
        .await?
        .context("the claim created a record")?;
    assert!(session_log_location(&record.metadata)?.is_none());
    let cohort_streams = cohort_stream_names(&fixture.js).await?;
    assert!(cohort_streams.is_empty(), "{cohort_streams:?}");
    let stream = fixture.js.get_stream(&fixture.stream_name).await?;
    assert_eq!(stream.cached_info().state.messages, 0);
    Ok(())
}

/// A message in the key's own stream with no record naming it blocks both
/// layouts. The probe counts it without reading it, so a payload that is no
/// log entry at all is refused as an orphan, not as a decoding failure.
#[tokio::test]
async fn an_observed_open_refuses_an_orphan_stream_without_decoding_it() -> Result<()> {
    let Some(fixture) = ClaimFixture::start(None).await? else {
        return Ok(());
    };
    fixture.seed_empty_stream().await?;
    fixture
        .js
        .publish(subject_for_session(&fixture.key), "not a log entry".into())
        .await?
        .await?;
    let legacy = initializer("alice").with_log_layout(SessionLogLayout::Legacy)?;
    for initializer in [legacy, cohort_initializer("test-agent")?] {
        let error = open_observed(&fixture, initializer)
            .await
            .expect_err("an orphan stream must block the claim");
        assert!(
            format!("{error:#}").contains("no canonical metadata"),
            "{error:#}"
        );
        assert!(fixture.store.get(&fixture.key).await?.is_none());
        let stream = fixture.js.get_stream(&fixture.stream_name).await?;
        assert_eq!(stream.cached_info().state.messages, 1);
    }
    let cohort_streams = cohort_stream_names(&fixture.js).await?;
    assert!(cohort_streams.is_empty(), "{cohort_streams:?}");
    Ok(())
}
