// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::support::{
    cluster_route, local_notify_subject, local_route, missing_target, receives,
    shared_notify_subject, Broker, CLUSTER, MISSING,
};
use harnx_runtime::{config::LOCAL_CLUSTER_KEY, session_log_layout::SessionLogLayout};
use harnx_session_delivery::{DeliveryOutcome, DeliveryRoute};
use std::time::Duration;

const ID: &str = "delivery-test-1";

fn enqueued(outcome: DeliveryOutcome) -> u64 {
    match outcome {
        DeliveryOutcome::Enqueued {
            seq,
            activation_error: None,
        } => seq,
        other => panic!("expected a woken delivery, got {other:?}"),
    }
}

#[tokio::test]
async fn a_local_delivery_appends_one_row_and_wakes_only_the_worker() {
    let b = Broker::start().await;
    let target = b.session(local_route(), SessionLogLayout::Cohort).await;
    let mut targeted = b.subscribe(local_notify_subject()).await;
    let mut shared = b.subscribe(shared_notify_subject(LOCAL_CLUSTER_KEY)).await;

    let seq = enqueued(b.delivery.deliver_text(&target, ID, "hello").await.unwrap());
    assert_eq!(
        b.user_messages(&target.storage_key).await,
        vec![(ID.to_owned(), "hello".to_owned())]
    );
    let woken = receives(&mut targeted, Duration::from_secs(10))
        .await
        .expect("the local worker's notify subject was published");
    assert!(woken.contains(&target.storage_key), "{woken}");
    assert!(
        receives(&mut shared, Duration::from_millis(300))
            .await
            .is_none(),
        "a local session must not be woken on the shared local-cluster subject"
    );

    // The same admission id replays the existing row.
    let replay = enqueued(
        b.delivery
            .deliver_text(&target, ID, "hello again")
            .await
            .unwrap(),
    );
    assert_eq!(replay, seq);
    assert_eq!(b.user_messages(&target.storage_key).await.len(), 1);
}

#[tokio::test]
async fn a_cluster_delivery_wakes_the_cluster_subject() {
    let b = Broker::start().await;
    let target = b.session(cluster_route(), SessionLogLayout::Cohort).await;
    let mut shared = b.subscribe(shared_notify_subject(CLUSTER)).await;
    let mut local_shared = b.subscribe(shared_notify_subject(LOCAL_CLUSTER_KEY)).await;

    let seq = enqueued(b.delivery.deliver_text(&target, ID, "hello").await.unwrap());
    let woken = receives(&mut shared, Duration::from_secs(10))
        .await
        .expect("the session cluster's notify subject was published");
    assert!(woken.contains(&target.storage_key), "{woken}");
    assert!(
        receives(&mut local_shared, Duration::from_millis(300))
            .await
            .is_none(),
        "a cluster session must not be woken on the local cluster's subject"
    );
    let replay = enqueued(b.delivery.deliver_text(&target, ID, "again").await.unwrap());
    assert_eq!(replay, seq);
    assert_eq!(
        b.user_messages(&target.storage_key).await,
        vec![(ID.to_owned(), "hello".to_owned())]
    );
}

#[tokio::test]
async fn an_unwakeable_session_keeps_the_row_and_reports_the_activation_error() {
    let b = Broker::start().await;
    let mut target = b.session(cluster_route(), SessionLogLayout::Cohort).await;
    // No valid notify subject for this cluster name: the append works, the wake-up fails.
    target.route = DeliveryRoute::Cluster {
        cluster: "no such cluster".into(),
    };
    match b.delivery.deliver_text(&target, ID, "hello").await.unwrap() {
        DeliveryOutcome::Enqueued {
            activation_error: Some(_),
            ..
        } => {}
        other => panic!("expected an activation error, got {other:?}"),
    }
    assert_eq!(b.user_messages(&target.storage_key).await.len(), 1);
}

#[tokio::test]
async fn a_missing_session_is_skipped_without_creating_anything() {
    let b = Broker::start().await;
    let target = missing_target();
    // No metadata bucket at all.
    assert!(matches!(
        b.delivery.deliver_text(&target, ID, "hello").await.unwrap(),
        DeliveryOutcome::Missing
    ));
    assert!(!b.metadata_bucket_exists().await);

    // A bucket holding other sessions, but not this one.
    b.session(local_route(), SessionLogLayout::Cohort).await;
    assert!(matches!(
        b.delivery.deliver_text(&target, ID, "hello").await.unwrap(),
        DeliveryOutcome::Missing
    ));
    b.assert_no_session(MISSING).await;
}

#[tokio::test]
async fn a_recreated_session_is_skipped_without_a_row() {
    let b = Broker::start().await;
    let target = b.session(local_route(), SessionLogLayout::Cohort).await;
    b.recreate(&target).await;
    assert!(matches!(
        b.delivery.deliver_text(&target, ID, "hello").await.unwrap(),
        DeliveryOutcome::Recreated
    ));
    assert!(b.user_messages(&target.storage_key).await.is_empty());
}

/// While the session runs a turn, the delivered prompt is admitted as steering input: its
/// admission binds to the running invocation instead of being refused or starting a new one.
#[tokio::test]
async fn a_delivery_into_a_running_turn_steers_that_turn() {
    let b = Broker::start().await;
    let route = local_route();
    let running = b
        .open(LOCAL_CLUSTER_KEY, &route, SessionLogLayout::Cohort)
        .await
        .with_external_admission()
        .with_admission_id("running-turn".into());
    // Admitted and never ended, so the session's admission head is this invocation.
    running.enqueue_text("long task").await.unwrap();
    let key = running.storage_key().to_owned();
    let invocation = running
        .metadata_store()
        .prompt_admission(&key, "running-turn")
        .await
        .unwrap()
        .expect("the running prompt has an admission binding")
        .invocation_id;
    let target = b.target(&key, route).await;

    enqueued(
        b.delivery
            .deliver_text(&target, "steer", "also do this")
            .await
            .unwrap(),
    );
    let binding = running
        .metadata_store()
        .prompt_admission(&key, "steer")
        .await
        .unwrap()
        .expect("the delivered prompt has an admission binding");
    assert_eq!(binding.invocation_id, invocation);
    assert_eq!(
        b.user_messages(&key).await,
        vec![
            ("running-turn".to_owned(), "long task".to_owned()),
            ("steer".to_owned(), "also do this".to_owned()),
        ]
    );
}
