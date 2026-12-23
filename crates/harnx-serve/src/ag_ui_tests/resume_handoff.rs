//! A resumed run routes its decisions, then resubscribes on the same actor
//! and hands its subscription over without a gap.

use super::actor_unavailable::{fake_handle, registry_with, run_body, subscription};
use super::*;
use crate::interrupt_resume::{InterruptResume, InterruptResumePayload, InterruptResumeStatus};
use crate::session_actor::{SessionCommand, SessionKey};
use std::time::Duration;

fn approval(interrupt_id: &str) -> InterruptResume {
    InterruptResume {
        interrupt_id: interrupt_id.to_string(),
        status: InterruptResumeStatus::Approved,
        payload: InterruptResumePayload {
            approved: true,
            reason: None,
        },
    }
}

fn refreshed_subscription() -> SubscribeResult {
    let mut refreshed = subscription(None);
    refreshed.history_warnings = vec!["refreshed after decision".to_string()];
    refreshed
}

fn resume_body(interrupt_id: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "threadId": Uuid::new_v4(),
        "runId": "resume",
        "state": {},
        "messages": [],
        "tools": [],
        "context": [],
        "forwardedProps": {},
        "resume": [{
            "interruptId": interrupt_id,
            "status": "resolved",
            "payload": {"approved": true}
        }]
    }))
    .unwrap()
}

/// The first subscription stays held until the refreshed one exists, so the
/// actor never sees zero subscribers (which would release external follow).
#[tokio::test]
async fn attach_for_run_resubscribes_before_releasing_first_subscription() {
    let _sandbox = TestConfigSandbox::new();
    let key = SessionKey::local("plain", "ag-ui-resume-handoff");
    let (handle, mut rx) = fake_handle(1);
    let (_config, registry) = registry_with(&key, handle);
    let actor = tokio::spawn(async move {
        let Some(SessionCommand::Subscribe { reply }) = rx.recv().await else {
            panic!("resume must attach before routing decisions");
        };
        let _ = reply.send(subscription(None));
        let Some(SessionCommand::HitlApprovalDecision {
            tool_call_id,
            approved,
            reply,
            ..
        }) = rx.recv().await
        else {
            panic!("resume must route the decision to the attached actor");
        };
        assert_eq!(tool_call_id, "tool-1");
        assert!(approved);
        let _ = reply.send(Ok(true));
        let Some(SessionCommand::Subscribe { reply }) = rx.recv().await else {
            panic!("the refreshed subscription must come before releasing the first");
        };
        // Releasing the first subscription only queues a task. Let it run, so
        // a release that came before this subscribe reaches the mailbox.
        tokio::task::yield_now().await;
        assert!(
            rx.try_recv().is_err(),
            "the first subscription must stay held until the second exists"
        );
        let _ = reply.send(refreshed_subscription());
        let Some(SessionCommand::Unsubscribe) = rx.recv().await else {
            panic!("the first subscription must be released after the handoff");
        };
        rx
    });

    let (attached, subscription, guard) =
        actor_calls::attach_for_run(&registry, &key, None, vec![approval("tool-1")])
            .await
            .expect("a successful decision keeps the run attached");
    assert_eq!(
        attached.actor_id, 1,
        "the stream stays on the checked actor"
    );
    assert_eq!(
        subscription.history_warnings,
        vec!["refreshed after decision".to_string()],
        "the stream starts from the refreshed subscription"
    );
    let mut rx = tokio::time::timeout(Duration::from_secs(5), actor)
        .await
        .expect("handoff should finish")
        .unwrap();
    assert!(
        rx.try_recv().is_err(),
        "the refreshed subscription stays held"
    );
    drop(guard);
    let released = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("dropping the returned guard releases the refreshed subscription");
    assert!(matches!(released, Some(SessionCommand::Unsubscribe)));
}

/// Run a resume against a live actor that answers its decision with `answer`
/// and keeps its mailbox open.
async fn resume_with_decision_answer(
    session: &str,
    answer: impl FnOnce(tokio::sync::oneshot::Sender<Result<bool, String>>) + Send + 'static,
) -> AgUiError {
    let sandbox = TestConfigSandbox::new();
    sandbox.write_agent("plain", "You are plain.");
    let key = SessionKey::local("plain", session);
    let (handle, mut rx) = fake_handle(1);
    let (config, registry) = registry_with(&key, handle);
    let actor = tokio::spawn(async move {
        let Some(SessionCommand::Subscribe { reply }) = rx.recv().await else {
            panic!("resume must attach before routing decisions");
        };
        let _ = reply.send(subscription(None));
        let Some(SessionCommand::HitlApprovalDecision { reply, .. }) = rx.recv().await else {
            panic!("resume must route the decision to the attached actor");
        };
        answer(reply);
        rx
    });
    let outcome = run_body(&config, &registry, session, &resume_body("tool-1")).await;
    drop(actor.await.unwrap());
    outcome.expect_err("an undelivered decision must fail the run")
}

/// The task routing a decision can die without the actor stopping. No answer
/// is the same retryable 503 whether or not the mailbox is still open.
#[tokio::test]
async fn ag_ui_resume_reports_unavailable_when_live_actor_drops_decision_reply() {
    let error = resume_with_decision_answer("ag-ui-resume-dropped", drop).await;
    assert_eq!(error, actor_calls::actor_unavailable());
    assert_eq!(error.status_code(), StatusCode::SERVICE_UNAVAILABLE);
}

/// A live actor that answers with a failure did reply; that stays a 500.
#[tokio::test]
async fn ag_ui_resume_reports_internal_error_when_live_actor_fails_decision() {
    let error = resume_with_decision_answer("ag-ui-resume-failed", |reply| {
        let _ = reply.send(Err("decision failed".into()));
    })
    .await;
    assert_eq!(error, AgUiError::Internal("decision failed".into()));
}

/// An actor that retires between taking the decision and the resubscribe is
/// the same retryable 503 as any other retirement, not an internal error.
#[tokio::test]
async fn ag_ui_resume_reports_unavailable_when_actor_retires_before_resubscribe() {
    let sandbox = TestConfigSandbox::new();
    sandbox.write_agent("plain", "You are plain.");
    let key = SessionKey::local("plain", "ag-ui-resume-retired");
    let (handle, mut rx) = fake_handle(1);
    let (config, registry) = registry_with(&key, handle);
    let actor = tokio::spawn(async move {
        let Some(SessionCommand::Subscribe { reply }) = rx.recv().await else {
            panic!("resume must attach before routing decisions");
        };
        let _ = reply.send(subscription(None));
        let Some(SessionCommand::HitlApprovalDecision { reply, .. }) = rx.recv().await else {
            panic!("resume must route the decision to the attached actor");
        };
        let _ = reply.send(Ok(true));
        let Some(SessionCommand::Subscribe { reply }) = rx.recv().await else {
            panic!("resume must resubscribe after the decision");
        };
        // Retirement: close admission, then answer with an identity error.
        rx.close();
        let _ = reply.send(subscription(Some("Session identity lost; attach again")));
    });

    let outcome = run_body(
        &config,
        &registry,
        "ag-ui-resume-retired",
        &resume_body("tool-1"),
    )
    .await;
    let Err(error) = outcome else {
        panic!("a retired actor must fail the resumed run");
    };
    assert!(matches!(error, AgUiError::Unavailable(_)), "{error:?}");
    assert_eq!(error.status_code(), StatusCode::SERVICE_UNAVAILABLE);
    actor.await.unwrap();
}
