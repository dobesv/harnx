// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::support::{cluster_route, local_route, missing_target, Broker, MISSING};
use harnx_runtime::session_log_layout::SessionLogLayout;
use harnx_session_delivery::DeliveryOutcome;

const ID: &str = "row-exists-test";

async fn finds_a_delivered_row(layout: SessionLogLayout) {
    let b = Broker::start().await;
    for route in [local_route(), cluster_route()] {
        let target = b.session(route, layout).await;
        assert!(!b.delivery.row_exists(&target, ID).await.unwrap());
        let outcome = b.delivery.deliver_text(&target, ID, "hello").await.unwrap();
        assert!(
            matches!(outcome, DeliveryOutcome::Enqueued { .. }),
            "{outcome:?}"
        );
        // A per-session stream holds the row only in the legacy layout; cohort sessions share one.
        assert_eq!(
            b.transcript_stream_exists(&target.storage_key).await,
            matches!(layout, SessionLogLayout::Legacy)
        );
        assert!(b.delivery.row_exists(&target, ID).await.unwrap());
        assert!(!b.delivery.row_exists(&target, "another-id").await.unwrap());
    }
}

#[tokio::test]
async fn finds_a_delivered_row_in_a_per_session_stream() {
    finds_a_delivered_row(SessionLogLayout::Legacy).await;
}

#[tokio::test]
async fn finds_a_delivered_row_in_a_cohort_stream() {
    finds_a_delivered_row(SessionLogLayout::Cohort).await;
}

#[tokio::test]
async fn a_missing_session_has_no_row_and_nothing_is_created() {
    let b = Broker::start().await;
    let target = missing_target();
    assert!(!b.delivery.row_exists(&target, ID).await.unwrap());
    assert!(!b.metadata_bucket_exists().await);

    b.session(local_route(), SessionLogLayout::Legacy).await;
    assert!(!b.delivery.row_exists(&target, ID).await.unwrap());
    b.assert_no_session(MISSING).await;
}

#[tokio::test]
async fn a_recreated_session_has_no_row_for_the_old_target() {
    let b = Broker::start().await;
    let target = b.session(local_route(), SessionLogLayout::Legacy).await;
    b.delivery.deliver_text(&target, ID, "hello").await.unwrap();
    assert!(b.delivery.row_exists(&target, ID).await.unwrap());
    b.recreate(&target).await;
    let created_at = harnx_session_delivery::session_metadata(&b.js, &target.storage_key)
        .await
        .unwrap()
        .unwrap()
        .created_at;
    assert!(!b.delivery.row_exists(&target, ID).await.unwrap());
    // Checking changed nothing about the new incarnation.
    assert_eq!(
        harnx_session_delivery::session_metadata(&b.js, &target.storage_key)
            .await
            .unwrap()
            .unwrap()
            .created_at,
        created_at
    );
}
