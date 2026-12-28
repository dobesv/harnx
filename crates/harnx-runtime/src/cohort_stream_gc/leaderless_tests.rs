//! A cohort stream that loses its leader, on a [`broker_without_leader_for`]
//! it. The test reads the stream through the domain's own API, which that
//! broker leaves alone.

use super::tests::{
    context, entries_under, idle_clock, instant, key_without_record, options, pass, prefix_days_ago,
};
use super::*;
use crate::nats_session_log::cohort_test_support::*;
use crate::session_log_layout::SessionLogLayout;
use async_nats::jetstream;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_info_that_names_no_leader_is_refused() {
    let location =
        CohortLocation::mint(Some(AGENT), &key_without_record(), chrono::Utc::now()).unwrap();
    let Some((_server, js)) = broker_without_leader_for(&location.stream).await else {
        return;
    };
    js.create_stream(location.stream_config(1).unwrap())
        .await
        .unwrap();
    let ctx = context(&js, None).await;

    let refused = ctx.fresh_stream_info(&location.stream).await.unwrap_err();

    assert!(
        format!("{refused:#}").contains("has no leader"),
        "{refused:#}"
    );
    let metadata_stream = ctx.metadata_store.kv_store().stream_name.clone();
    assert!(
        ctx.fresh_stream_info(&metadata_stream)
            .await
            .unwrap()
            .is_some(),
        "a stream whose leader answers is read as before"
    );
}

/// The stream that lost its leader is old and, by its replica's answer,
/// empty. Its listing is refused: the pass counts one error, keeps its
/// prefix, does not remove it, and keeps a key with no record whose other
/// prefix it did list. A superseded prefix needs no other log of its key
/// and is still purged.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stream_whose_listing_names_no_leader_is_counted_kept_and_not_removed() {
    let now = idle_clock();
    let key = key_without_record();
    let lost =
        CohortLocation::mint(Some(AGENT), &key, instant(now) - chrono::Duration::days(3)).unwrap();
    let Some((_server, js)) = broker_without_leader_for(&lost.stream).await else {
        return;
    };
    js.create_stream(lost.stream_config(1).unwrap())
        .await
        .unwrap();
    store_entries(&js, &lost, 1, 2).await;
    let listed = prefix_days_ago(&js, &key, instant(now), 0, 2).await;
    let mut created_again = record(AGENT, &new_id(), SessionLogLayout::Cohort);
    created_again.created_at = instant(now);
    let first =
        CohortLocation::mint(Some(AGENT), &created_again.storage_key(), instant(now)).unwrap();
    let (created_again, superseded) =
        store_session(&js, with_location(&created_again, &first), 2).await;
    let current = created_again_with_an_entry(&js, &created_again, &superseded).await;
    let ctx = context(&js, None).await;

    let stats = pass(&ctx, now, &options(5)).await;

    assert_eq!(
        stats,
        CohortCleanupStats {
            streams: 2,
            prefixes: 3,
            idle_orphans: 2,
            purged: 1,
            entries_purged: 2,
            kept_unlisted: 1,
            errors: 1,
            ..Default::default()
        }
    );
    let direct = jetstream::with_domain(js.client(), LEADERLESS_DOMAIN);
    assert_eq!(entries_under(&direct, &lost).await, 2, "stream kept");
    assert_eq!(entries_under(&direct, &listed).await, 2);
    assert_eq!(entries_under(&direct, &superseded).await, 0);
    assert_eq!(entries_under(&direct, &current).await, 1);
}
