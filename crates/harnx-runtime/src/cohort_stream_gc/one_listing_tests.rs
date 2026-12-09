//! On a cluster with no `SESSIONS_` stream, the cohort sweep adds no request
//! to the `SESSION_` sweep's: both run from one listing of the streams. The
//! requests are counted as the messages the context's connection sent.

use super::tests::{context, options};
use super::*;
use crate::nats_session_log::cohort_test_support::broker;
use crate::nats_session_log::{stream_name_for_session, subject_for_session};
use crate::session_stream_gc::orphan_cleanup_passes;
use async_nats::jetstream::{self, Context};
use std::sync::atomic::Ordering;

fn requests_sent(js: &Context) -> u64 {
    js.client()
        .statistics()
        .out_messages
        .load(Ordering::Relaxed)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cluster_without_cohort_streams_gets_one_stream_listing_and_no_cohort_request() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    // A `SESSION_` stream with no record, written now: listed, and too
    // recent for the sweep to read anything else about it.
    let key = harnx_core::session_identity::session_key(Some("agent"), "one-listing");
    js.create_stream(jetstream::stream::Config {
        name: stream_name_for_session(&key),
        subjects: vec![subject_for_session(&key)],
        ..Default::default()
    })
    .await
    .unwrap();
    js.publish(subject_for_session(&key), "entry".into())
        .await
        .unwrap()
        .await
        .unwrap();
    let ctx = context(&js, None).await;
    let now = chrono::Utc::now().timestamp().unsigned_abs();

    let before = requests_sent(&js);
    let cohort = cohort_cleanup_pass(&ctx, &[], now, &options(5)).await;
    let after_cohort = requests_sent(&js);
    let report = orphan_cleanup_passes(&ctx, None, now, &options(5))
        .await
        .unwrap();
    let after_both = requests_sent(&js);

    assert_eq!(cohort, CohortCleanupStats::default());
    assert_eq!(after_cohort - before, 0, "the cohort pass sent requests");
    assert_eq!(
        after_both - after_cohort,
        1,
        "one page of the stream listing, as the SESSION_ sweep alone sends"
    );
    assert_eq!(
        (report.streams.streams, report.streams.idle),
        (1, 0),
        "{report:?}"
    );
    assert_eq!(report.cohort, CohortCleanupStats::default());
}
