//! Attachment setup must fail without waiting for broker recovery.

use super::*;
use harnx_nats_common::recovery::RECOVERY_TIMEOUT;

#[tokio::test]
async fn nats_observer_attach_disconnect_during_setup_returns_within_budget() -> Result<()> {
    let mut fixture = Fixture::new(false).await?;
    let client = async_nats::ConnectOptions::new()
        .client_capacity(1)
        .max_reconnects(None)
        .reconnect_delay_callback(|_| Duration::from_millis(10))
        .connect(fixture._server.url())
        .await?;
    let js = async_nats::jetstream::new(client.clone());
    js.query_account().await?;

    // Fill the single command slot before starting setup on this current-thread
    // runtime. SUB waits for that slot; the handler then disconnects before it
    // can process the setup's Flush. No sleep or broker-recovery race is needed.
    client.force_reconnect().await?;
    let storage_key = fixture.metadata.storage_key();
    let attach = SessionObserver::attach(
        js,
        &storage_key,
        fixture.store.clone(),
        fixture.metadata.created_at,
    );
    tokio::pin!(attach);
    let started = std::time::Instant::now();
    assert!(futures_util::poll!(&mut attach).is_pending());
    fixture._server.kill();

    let outcome = tokio::time::timeout(RECOVERY_TIMEOUT + Duration::from_secs(10), attach)
        .await
        .context("observer attach waited for broker recovery instead of its setup deadline")?;
    let error = match outcome {
        Ok(_) => anyhow::bail!("observer attached while broker remained down"),
        Err(error) => error,
    };
    assert!(
        error
            .chain()
            .any(|cause| cause.is::<tokio::time::error::Elapsed>()),
        "expected setup timeout, got {error:#}"
    );
    assert!(
        error
            .to_string()
            .contains("Timed out setting up observer subscription"),
        "missing observer setup context: {error:#}"
    );
    assert_ne!(
        client.connection_state(),
        async_nats::connection::State::Connected
    );
    eprintln!(
        "observer attach returned after {:?} without broker recovery: {error:#}",
        started.elapsed()
    );
    Ok(())
}
