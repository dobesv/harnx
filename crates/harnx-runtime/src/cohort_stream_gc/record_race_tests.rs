//! A record created, or a lease taken, for an orphan key while the guarded
//! purge reads its other guards. The purge is paused at the info request for
//! the key's own `SESSION_` stream
//! ([`crate::session_stream_gc::paused_stream_info`]) while the test writes
//! the record or the lease.

use super::*;
use crate::nats_session_log::cohort_test_support::*;
use crate::nats_session_metadata::SessionMetadataStore;
use crate::session_log_layout::SessionLogLayout;
use crate::session_stream_gc::paused_stream_info::{
    change_while_paused, paused_at_own_stream_info,
};
use async_nats::jetstream;
use futures_util::TryStreamExt;

// qual:test_helper
async fn entries_under(js: &jetstream::Context, location: &CohortLocation) -> usize {
    js.get_stream(&location.stream)
        .await
        .unwrap()
        .info_with_subjects(location.entries_filter())
        .await
        .unwrap()
        .try_fold(0, |total, (_, count)| async move { Ok(total + count) })
        .await
        .unwrap()
}

/// A window past the default retention, so an entry written now is idle.
fn idle_window() -> OrphanStreamCleanupWindow {
    OrphanStreamCleanupWindow {
        now_unix_secs: chrono::Utc::now().timestamp().unsigned_abs() + 2 * 24 * 60 * 60,
        idle_secs: 24 * 60 * 60,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_record_created_while_the_guards_are_read_keeps_the_session() {
    let metadata = record(AGENT, &new_id(), SessionLogLayout::Cohort);
    let key = metadata.storage_key();
    let Some((_server, js, pause)) = paused_at_own_stream_info(&key).await else {
        return;
    };
    let (metadata, location) = store_session(&js, metadata, 2).await;
    purge_record(&js, &key).await;
    let metadata_store = SessionMetadataStore::ensure(&js, 1).await.unwrap();
    let ctx = StreamGcContext::from_parts(js.clone(), metadata_store, None);
    let window = idle_window();

    // The owner read finds no record; the session is created again before
    // the own-stream guard is answered.
    let (purged, ()) = tokio::join!(
        purge_orphan_prefix_guarded(&ctx, &location, Siblings::Listed(&[]), window),
        change_while_paused(pause, put_record(&js, &metadata))
    );

    assert_eq!(purged.unwrap(), GuardedPrefixPurge::Named);
    assert_eq!(entries_under(&js, &location).await, 2);
    assert!(ctx.metadata_present(&key).await.unwrap());
}

/// The lease is read after the key's other logs, so a lease taken while
/// they are read keeps the session.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lease_taken_while_the_other_logs_are_read_keeps_the_session() {
    let metadata = record(AGENT, &new_id(), SessionLogLayout::Cohort);
    let key = metadata.storage_key();
    let Some((_server, js, pause)) = paused_at_own_stream_info(&key).await else {
        return;
    };
    let (_, location) = store_session(&js, metadata, 2).await;
    purge_record(&js, &key).await;
    let leases = js
        .create_key_value(jetstream::kv::Config {
            bucket: "harnx_leases".into(),
            history: 5,
            ..Default::default()
        })
        .await
        .unwrap();
    let metadata_store = SessionMetadataStore::ensure(&js, 1).await.unwrap();
    let ctx = StreamGcContext::from_parts(js.clone(), metadata_store, Some(leases.clone()));

    let take_lease = async {
        let lease = crate::nats_lease::NatsLeaseConfig::default().key_for_session(&key);
        leases.put(lease, "held".into()).await.unwrap();
    };
    let (purged, ()) = tokio::join!(
        purge_orphan_prefix_guarded(&ctx, &location, Siblings::Listed(&[]), idle_window()),
        change_while_paused(pause, take_lease)
    );

    assert_eq!(purged.unwrap(), GuardedPrefixPurge::Active);
    assert_eq!(entries_under(&js, &location).await, 2);
}
