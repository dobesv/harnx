//! Ordered consumers past the server's first flow-control window.
//!
//! An ordered push consumer has flow control on. Once a window of
//! undelivered bytes is pending, the server asks the client to answer on
//! `$JS.FC.<stream>.<consumer>.<id>` and delivers nothing more until it does.
//! A role that may not publish there stops receiving after the first window,
//! so these tests deliver more than one.

use super::{collect_within, follow, Restricted, DEADLINE};
use anyhow::{Context, Result};
use async_nats::jetstream::{self, consumer::DeliverPolicy, kv, stream::Config as StreamConfig};
use chrono::Utc;
use futures::StreamExt;
use harnx_runtime::{
    nats_lease::{ensure_lease_bucket, NatsLeaseConfig},
    nats_session_log::{stream_name_for_session, subject_for_session},
    nats_session_metadata::SessionMetadataStore,
    session_log_layout::CohortLocation,
};
use std::time::Duration;

/// How many entries each test delivers, and how large each is. Without the
/// grant, delivery stopped after 2 MiB, 32 of these entries; 48 of them is
/// half a window more.
const ENTRIES: usize = 48;
const ENTRY_BYTES: usize = 64 * 1024;

/// The worker follows session logs of both layouts with the session log's
/// follower. The backend follows no session log with a consumer; its only
/// ordered consumers are on its two KV buckets, so it watches a key in each.
#[tokio::test]
async fn restricted_roles_can_follow_a_log_past_the_flow_control_window() -> Result<()> {
    harnx_core::require_nextest();
    tokio::time::timeout(DEADLINE, async {
        worker_follows_a_legacy_log()
            .await
            .context("worker, legacy session log")?;
        worker_follows_a_cohort_log()
            .await
            .context("worker, cohort session log")?;
        backend_watches_a_key_in_each_bucket().await
    })
    .await
    .context("flow control deadline")?
}

async fn worker_follows_a_legacy_log() -> Result<()> {
    let Restricted {
        _broker,
        client,
        mut error_rx,
        js,
    } = Restricted::start("worker", "worker_test_password").await?;
    let storage_key = "flow_control_legacy";
    let subject = subject_for_session(storage_key);
    let stream = js
        .create_stream(StreamConfig {
            name: stream_name_for_session(storage_key),
            subjects: vec![subject.clone()],
            ..Default::default()
        })
        .await?;
    publish_entries(&js, |_| subject.clone()).await?;
    let follower = follow(
        &client,
        &stream,
        subject,
        DeliverPolicy::ByStartSequence { start_sequence: 1 },
    )
    .await?;
    let delivered = collect_within(follower, ENTRIES).await?;
    let sequences: Vec<u64> = delivered
        .iter()
        .map(|message| message.info().map(|info| info.stream_sequence))
        .collect::<std::result::Result<_, _>>()
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    assert_eq!(sequences, (1..=ENTRIES as u64).collect::<Vec<_>>());
    no_server_error(&mut error_rx)
}

async fn worker_follows_a_cohort_log() -> Result<()> {
    let Restricted {
        _broker,
        client,
        mut error_rx,
        js,
    } = Restricted::start("worker", "worker_test_password").await?;
    let location = CohortLocation::mint(Some("test-agent"), "flow_control_cohort", Utc::now())?;
    let stream = js.create_stream(location.stream_config(1)?).await?;
    publish_entries(&js, |number| location.entry_subject(number)).await?;
    let follower = follow(
        &client,
        &stream,
        location.entries_filter(),
        DeliverPolicy::All,
    )
    .await?;
    let delivered = collect_within(follower, ENTRIES).await?;
    let subjects: Vec<String> = delivered.iter().map(|m| m.subject.to_string()).collect();
    let expected: Vec<String> = (1..=ENTRIES as u64)
        .map(|number| location.entry_subject(number))
        .collect();
    assert_eq!(subjects, expected);
    no_server_error(&mut error_rx)
}

async fn backend_watches_a_key_in_each_bucket() -> Result<()> {
    let Restricted {
        _broker,
        client: _,
        mut error_rx,
        js,
    } = Restricted::start("a2a_backend", "a2a_backend_test_password").await?;
    let metadata = SessionMetadataStore::ensure(&js, 1).await?;
    watch_past_window(metadata.kv_store(), "sessions/flow_control/a2a/context")
        .await
        .context("backend, metadata KV watch")?;
    no_server_error(&mut error_rx)?;
    let lease_config = NatsLeaseConfig {
        replicas: 1,
        ..NatsLeaseConfig::default()
    };
    let leases = ensure_lease_bucket(&js, &lease_config).await?;
    watch_past_window(&leases, "sessions/flow_control/a2a/lock")
        .await
        .context("backend, lease KV watch")?;
    no_server_error(&mut error_rx)
}

/// A watch on one key, the kind the A2A store opens while it waits for a task
/// to settle, receiving [`ENTRIES`] updates. Each update is written once the
/// watch has delivered the one before: the bucket keeps one revision per key,
/// so a revision overwritten before delivery would never arrive.
async fn watch_past_window(kv: &kv::Store, key: &str) -> Result<()> {
    let mut watch = kv.watch(key).await?;
    let value = "x".repeat(ENTRY_BYTES);
    let mut delivered = 0;
    tokio::time::timeout(Duration::from_secs(30), async {
        while delivered < ENTRIES {
            let revision = kv.put(key, value.clone().into()).await?;
            let update = watch.next().await.context("the watch ended")??;
            assert_eq!(update.revision, revision, "the watch delivers each update");
            delivered += 1;
        }
        anyhow::Ok(())
    })
    .await
    .with_context(|| format!("{delivered} of {ENTRIES} arrived in 30 s"))?
}

/// Entries 1 to [`ENTRIES`], each [`ENTRY_BYTES`] long and acknowledged, on
/// the subject `subject` gives each number.
async fn publish_entries(js: &jetstream::Context, subject: impl Fn(u64) -> String) -> Result<()> {
    let payload = "x".repeat(ENTRY_BYTES);
    for number in 1..=ENTRIES as u64 {
        js.publish(subject(number), payload.clone().into())
            .await?
            .await?;
    }
    Ok(())
}

fn no_server_error(error_rx: &mut tokio::sync::mpsc::UnboundedReceiver<String>) -> Result<()> {
    match error_rx.try_recv() {
        Ok(error) => anyhow::bail!("the broker reported an error to the role: {error}"),
        Err(_) => Ok(()),
    }
}
