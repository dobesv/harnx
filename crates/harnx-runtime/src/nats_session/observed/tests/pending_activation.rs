//! Whether attach-time activation recovery might act on a plan, decided
//! without the control session recovery itself needs.

use super::replay_branches::{calls, cancel};
use super::*;
use crate::nats_session::observed_activation_may_be_pending;

/// A finished turn leaves its admission at the head, closed by the turn's end.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_idle_plan_has_no_pending_activation() {
    let (_server, session, log) = fixture("idle-turn").await;
    let receipt = session
        .admit_observed_input(&input("first"), None)
        .await
        .unwrap();
    log.append_event_async(&message("reply", MessageRole::Assistant, "done"))
        .await
        .unwrap();
    log.append_event_async(&terminal(receipt.user_msg_seq()))
        .await
        .unwrap();
    assert!(session
        .metadata_store
        .admission_head(&session.storage_key)
        .await
        .unwrap()
        .is_some());

    let plan = session.observer_plan().await.unwrap();
    assert!(!observed_activation_may_be_pending(&plan).await.unwrap());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_plan_with_an_unanswered_cancel_may_be_pending() {
    let (_server, session, log) = fixture("wind-up").await;
    for entry in [
        message("prompt", MessageRole::User, "work"),
        calls(&[Some("open")]),
        cancel(),
    ] {
        log.append_event_async(&entry).await.unwrap();
    }
    let plan = session.observer_plan().await.unwrap();
    assert!(plan.activation_state().0.is_some());

    assert!(observed_activation_may_be_pending(&plan).await.unwrap());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_resumable_prompt_may_be_pending() {
    let (_server, session, log) = fixture("resumable").await;
    for entry in [
        message("prompt", MessageRole::User, "work"),
        calls(&[Some("open")]),
    ] {
        log.append_event_async(&entry).await.unwrap();
    }
    let plan = session.observer_plan().await.unwrap();
    assert!(plan.activation_state().1);

    assert!(observed_activation_may_be_pending(&plan).await.unwrap());
}

/// An admitted prompt with no reply yet: only the admission says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_open_admission_may_be_pending() {
    let (_server, session, _log) = fixture("admitted").await;
    session
        .admit_observed_input(&input("first"), None)
        .await
        .unwrap();
    let plan = session.observer_plan().await.unwrap();
    assert_eq!(plan.activation_state(), (None, false));

    assert!(observed_activation_may_be_pending(&plan).await.unwrap());
}
