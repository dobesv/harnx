//! A guarded cascade entry that fails after the A2A fence. The fence purges
//! the session's A2A context before the entry closes the session's cohort
//! log, so a close that fails there has already changed the session, and
//! the pass must not report the failure as one that changed nothing.
//!
//! The race pauses the pass at a broker request it makes anyway: a
//! `mappings` rule sends the metadata bucket's reads to a test subject, and
//! a forwarder passes them on through the domain's own API, letting the
//! test write first when the request is the fence's first read.
use super::{cleanup_options, local_nats_config, metadata_key, seed_session_record};
use crate::common::spawn_configured_nats_server;
use anyhow::{Context as _, Result};
use async_nats::jetstream::kv::Operation;
use futures_util::{FutureExt, StreamExt};
use harnx_core::require_nextest;
use harnx_runtime::manual_session_cleanup::{
    run_manual_cleanup_with, CleanupTestHook, ManualCleanupOverrides, SessionCleanupStatus,
};
use harnx_runtime::nats_session_metadata::{
    SessionInitializer, SessionMetadata, SESSION_METADATA_BUCKET,
};
use harnx_runtime::session_log_layout::SessionLogLayout;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

const DOMAIN: &str = "cleanup";
const REDIRECTED: &str = "tests.redirected";
const WAIT: Duration = Duration::from_secs(60);

/// Forward every request the broker maps to [`REDIRECTED`] to the metadata
/// bucket's message API. Once `armed`, hold the next one that reads an A2A
/// registry key, hand the test a sender through the returned channel, and
/// forward it when the test sends or drops it.
// qual:test_helper
async fn forward(
    client: async_nats::Client,
    armed: Arc<AtomicBool>,
) -> Result<mpsc::Receiver<oneshot::Sender<()>>> {
    let mut requests = client.subscribe(REDIRECTED).await?;
    client.flush().await?;
    let (pauses, paused) = mpsc::channel(1);
    tokio::spawn(async move {
        let target = format!("$JS.{DOMAIN}.API.STREAM.MSG.GET.KV_{SESSION_METADATA_BUCKET}");
        while let Some(request) = requests.next().await {
            let registry_read = request
                .payload
                .windows("a2a.registry.".len())
                .any(|window| window == b"a2a.registry.");
            if registry_read && armed.swap(false, Ordering::SeqCst) {
                let (release, released) = oneshot::channel();
                if pauses.send(release).await.is_ok() {
                    let _ = released.await;
                }
            }
            let Ok(reply) = client.request(target.clone(), request.payload).await else {
                return;
            };
            if let Some(reply_to) = request.reply {
                let _ = client.publish(reply_to, reply.payload).await;
            }
        }
    });
    Ok(paused)
}

/// The pass admitted a stale cohort session with a settled A2A context, and
/// its record was written again while the fence was taken. The close's
/// compare-and-swap fails the entry, after the fence purged the A2A context:
/// the session is reported failed with partial effects possible, its
/// record is the one written, still open, and its context is gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_close_that_fails_after_the_fence_reports_partial_effects() -> Result<()> {
    require_nextest();
    let config = format!(
        "jetstream: {{ domain: {DOMAIN} }}\nmappings: {{ \"$JS.API.STREAM.MSG.GET.KV_{SESSION_METADATA_BUCKET}\": \"{REDIRECTED}\" }}"
    );
    let Some(server) = spawn_configured_nats_server(&config).await? else {
        return Ok(());
    };
    let armed = Arc::new(AtomicBool::new(false));
    let mut paused = forward(async_nats::connect(server.url()).await?, armed.clone()).await?;
    let config = local_nats_config(server.url());
    let jetstream = config.nats_jetstream("local").await?;

    let metadata = SessionMetadata::new(
        "manual-cohort-fenced",
        SessionInitializer::named("gc-agent", Default::default())
            .with_log_layout(SessionLogLayout::Cohort)?,
    );
    let stale = seed_session_record(&jetstream, metadata, 1, false).await?;
    let context_key = format!("sessions/{}/a2a/context", stale.storage_key);
    stale
        .metadata_store
        .kv_store()
        .put(
            &context_key,
            serde_json::to_vec(&serde_json::json!({"state": {"active": null}}))?.into(),
        )
        .await?;
    let record_key = metadata_key(&stale.storage_key);
    let record = stale
        .metadata_store
        .kv_store()
        .get(&record_key)
        .await?
        .context("the seeded record")?;

    let arm: CleanupTestHook = Arc::new(move |_: &str| {
        armed.store(true, Ordering::SeqCst);
        async {}.boxed()
    });
    let pass = run_manual_cleanup_with(
        &config,
        "local",
        cleanup_options(1, 100, false),
        ManualCleanupOverrides {
            after_admission: Some(arm),
            ..ManualCleanupOverrides::default()
        },
    );
    let at_fence = async {
        let release = tokio::time::timeout(WAIT, paused.recv())
            .await?
            .context("the forwarder stopped")?;
        let written = stale
            .metadata_store
            .kv_store()
            .put(&record_key, record.clone())
            .await?;
        let _ = release.send(());
        Ok(written)
    };
    let (outcome, written) = tokio::try_join!(pass, at_fence)?;

    assert!(outcome.failed, "{outcome:?}");
    let report = &outcome.report;
    assert_eq!((report.attempted, report.errors), (1, 1), "{report:?}");
    let result = &report.sessions[0];
    assert_eq!(result.status, SessionCleanupStatus::Failed, "{result:?}");
    assert!(result.partial_possible, "the fence purged the A2A context");
    let detail = result.detail.as_deref().unwrap_or_default();
    assert!(
        detail.contains("changed while the cleanup was closing its log"),
        "{detail}"
    );

    let entry = stale
        .metadata_store
        .kv_store()
        .entry(&record_key)
        .await?
        .context("the record")?;
    assert_eq!((entry.operation, entry.revision), (Operation::Put, written));
    assert_eq!(
        entry.value, record,
        "the record is the one written, still open"
    );
    let context = stale.metadata_store.kv_store().entry(&context_key).await?;
    assert!(
        context.is_none_or(|context| context.operation != Operation::Put),
        "the fence purged the A2A context"
    );
    Ok(())
}
