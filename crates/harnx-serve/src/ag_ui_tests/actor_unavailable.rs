//! AG-UI runs against actors that retire, stop or report a failed observer.

use super::*;
use crate::session_actor::{
    PromptResult, SessionCommand, SessionHandle, SessionKey, SessionRegistry, SessionState,
    SubscribeResult,
};
use std::time::Duration;
use tokio::sync::mpsc;

pub(super) fn subscription(observer_error: Option<&str>) -> SubscribeResult {
    let events = crate::local_events::LocalEventSender::channel(1).subscribe();
    SubscribeResult {
        observer_error: observer_error.map(str::to_owned),
        snapshot: HistorySnapshot::default(),
        history_warnings: vec![],
        state: SessionState::Idle,
        events,
        observer: None,
        log_entries: None,
        tokens_usage: None,
        session_base: None,
    }
}

pub(super) fn fake_handle(actor_id: u64) -> (SessionHandle, mpsc::Receiver<SessionCommand>) {
    let (tx, rx) = mpsc::channel(4);
    (SessionHandle { tx, actor_id }, rx)
}

pub(super) fn registry_with(key: &SessionKey, handle: SessionHandle) -> (Config, SessionRegistry) {
    let config = crate::session_actor::load_base_config_for_tests();
    let registry = SessionRegistry::new(config.clone());
    registry.insert_handle_for_tests(key.clone(), handle);
    (config, registry)
}

/// A registry whose actor for `key` retires on its first subscribe: it closes
/// its mailbox, registers a replacement and answers with an identity error.
/// Returns the replacement's mailbox and the retiring actor's task.
fn retiring_registry(
    key: &SessionKey,
) -> (
    Config,
    SessionRegistry,
    mpsc::Receiver<SessionCommand>,
    tokio::task::JoinHandle<()>,
) {
    let (retired, mut retired_rx) = fake_handle(1);
    let (config, registry) = registry_with(key, retired);
    let (replacement, replacement_rx) = fake_handle(2);
    let swap = (registry.clone(), key.clone());
    let retired_actor = tokio::spawn(async move {
        let Some(SessionCommand::Subscribe { reply }) = retired_rx.recv().await else {
            panic!("run must subscribe first");
        };
        // Retirement: close admission and deregister before answering.
        retired_rx.close();
        swap.0.insert_handle_for_tests(swap.1, replacement);
        let _ = reply.send(subscription(Some("Session identity lost; attach again")));
    });
    (config, registry, replacement_rx, retired_actor)
}

async fn run(config: &Config, registry: &SessionRegistry, session: &str) -> Result<(), AgUiError> {
    let body = ag_ui_request_body("run", "hello again");
    run_body(config, registry, session, &body).await
}

pub(super) async fn run_body(
    config: &Config,
    registry: &SessionRegistry,
    session: &str,
    body: &[u8],
) -> Result<(), AgUiError> {
    tokio::time::timeout(
        Duration::from_secs(5),
        ag_ui_run_with_call_fn(config, registry, "plain", session, body, None),
    )
    .await
    .expect("AG-UI run should answer")
    .map(|_| ())
}

/// The first prompted run after the session was deleted and recreated
/// reaches the replacement actor instead of panicking on the retired one.
#[tokio::test]
async fn ag_ui_run_reattaches_when_actor_retires_during_subscribe() {
    let sandbox = TestConfigSandbox::new();
    sandbox.write_agent("plain", "You are plain.");
    let key = SessionKey::local("plain", "ag-ui-retired-actor");
    let (config, registry, mut current_rx, retired_actor) = retiring_registry(&key);
    let current_actor = tokio::spawn(async move {
        let Some(SessionCommand::Subscribe { reply }) = current_rx.recv().await else {
            panic!("run must attach to the replacement actor");
        };
        let _ = reply.send(subscription(None));
        let Some(SessionCommand::Prompt { text, reply, .. }) = current_rx.recv().await else {
            panic!("the replacement actor must receive the prompt");
        };
        assert_eq!(text, "hello again");
        let _ = reply.send(PromptResult::Rejected {
            reason: "reached replacement".into(),
        });
        // A live actor keeps its mailbox open; a closed one would turn the
        // rejection into a retirement 503.
        current_rx
    });

    let outcome = run(&config, &registry, "ag-ui-retired-actor").await;
    assert_eq!(
        outcome,
        Err(AgUiError::Conflict("reached replacement".into()))
    );
    retired_actor.await.unwrap();
    current_actor.await.unwrap();
}

/// A failed observer can't classify the message, so the run admits nothing.
#[tokio::test]
async fn ag_ui_run_refuses_prompt_when_subscription_reports_observer_error() {
    let sandbox = TestConfigSandbox::new();
    sandbox.write_agent("plain", "You are plain.");
    let key = SessionKey::local("plain", "ag-ui-observer-error");
    let (handle, mut rx) = fake_handle(1);
    let (config, registry) = registry_with(&key, handle);
    let actor = tokio::spawn(async move {
        let Some(SessionCommand::Subscribe { reply }) = rx.recv().await else {
            panic!("run must subscribe first");
        };
        let _ = reply.send(subscription(Some("Failed to follow session: broker down")));
        // Only the guard's unsubscribe may follow; never a prompt.
        if let Some(command) = rx.recv().await {
            assert!(
                matches!(command, SessionCommand::Unsubscribe),
                "no prompt may be admitted"
            );
        }
    });

    let outcome = run(&config, &registry, "ag-ui-observer-error").await;
    assert_eq!(
        outcome,
        Err(AgUiError::Internal(
            "Failed to follow session: broker down".into()
        ))
    );
    actor.await.unwrap();
}

#[tokio::test]
async fn ag_ui_run_returns_unavailable_when_actor_drops_prompt_reply() {
    let sandbox = TestConfigSandbox::new();
    sandbox.write_agent("plain", "You are plain.");
    let key = SessionKey::local("plain", "ag-ui-dropped-prompt");
    let (handle, mut rx) = fake_handle(1);
    let (config, registry) = registry_with(&key, handle);
    let actor = tokio::spawn(async move {
        let Some(SessionCommand::Subscribe { reply }) = rx.recv().await else {
            panic!("run must subscribe first");
        };
        let _ = reply.send(subscription(None));
        let Some(SessionCommand::Prompt { reply, .. }) = rx.recv().await else {
            panic!("run must prompt");
        };
        drop(reply);
        rx
    });

    let outcome = run(&config, &registry, "ag-ui-dropped-prompt").await;
    let Err(error) = outcome else {
        panic!("a dropped prompt reply must fail the run");
    };
    assert!(matches!(error, AgUiError::Unavailable(_)), "{error:?}");
    assert_eq!(error.status_code(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(error.error_code(), None);
    assert_eq!(
        error.to_string(),
        "session actor unavailable; retry the request"
    );
    drop(actor.await.unwrap());
}

#[tokio::test]
async fn actor_requests_report_unavailable_instead_of_panicking() {
    // Mailbox closed before the request is sent.
    let (closed, closed_rx) = fake_handle(1);
    drop(closed_rx);
    assert!(matches!(
        actor_calls::subscribe(&closed, None).await,
        Err(AgUiError::Unavailable(_))
    ));
    assert!(matches!(
        prompt(&closed, "hi", Default::default()).await,
        Err(AgUiError::Unavailable(_))
    ));

    // Request accepted, reply dropped (a retiring actor drains its mailbox).
    let (dropping, mut dropping_rx) = fake_handle(2);
    let drain = tokio::spawn(async move { while dropping_rx.recv().await.is_some() {} });
    assert!(matches!(
        actor_calls::subscribe(&dropping, None).await,
        Err(AgUiError::Unavailable(_))
    ));
    drop(dropping);
    drain.await.unwrap();
}

/// A retired actor's replacement can itself be gone; that is a clean error.
#[tokio::test]
async fn subscribe_current_reports_unavailable_when_replacement_drops_reply() {
    let _sandbox = TestConfigSandbox::new();
    let key = SessionKey::local("plain", "ag-ui-replacement-gone");
    let (_config, registry, mut replacement_rx, retired_actor) = retiring_registry(&key);
    let replacement_actor = tokio::spawn(async move {
        let Some(SessionCommand::Subscribe { reply }) = replacement_rx.recv().await else {
            panic!("expected subscribe on the replacement");
        };
        drop(reply);
        replacement_rx
    });
    let outcome = actor_calls::subscribe_current(&registry, &key, None).await;
    assert!(matches!(outcome, Err(AgUiError::Unavailable(_))));
    retired_actor.await.unwrap();
    drop(replacement_actor.await.unwrap());
}

/// A guarded request needs the actor attached to the incarnation the access
/// guard authorized. An actor with no confirmed incarnation is refused, and
/// the subscription the check took is released.
#[tokio::test]
async fn subscribe_current_refuses_unconfirmed_incarnation_for_guarded_request() {
    let _sandbox = TestConfigSandbox::new();
    let key = SessionKey::local("plain", "ag-ui-unconfirmed-incarnation");
    let (handle, mut rx) = fake_handle(1);
    let (_config, registry) = registry_with(&key, handle);
    let expected = chrono::DateTime::UNIX_EPOCH;
    let actor = tokio::spawn(async move {
        let Some(SessionCommand::Guarded {
            authorized,
            request: crate::session_actor::GuardedRequest::Subscribe(reply),
        }) = rx.recv().await
        else {
            panic!("expected guarded subscribe");
        };
        assert_eq!(authorized, expected);
        let _ = reply.send(subscription(None));
        assert!(matches!(rx.recv().await, Some(SessionCommand::Unsubscribe)));
    });
    let outcome = actor_calls::subscribe_current(&registry, &key, Some(expected)).await;
    let Err(AgUiError::Unavailable(message)) = outcome else {
        panic!("a guarded request must not use an unconfirmed incarnation");
    };
    assert_eq!(message, crate::ag_ui_rpc::INCARNATION_CHANGED);
    actor.await.unwrap();
}

/// A resume decision the actor can't take because it stopped is a 503 the
/// client can retry, not an internal error.
#[tokio::test]
async fn ag_ui_resume_reports_unavailable_when_actor_stops() {
    let sandbox = TestConfigSandbox::new();
    sandbox.write_agent("plain", "You are plain.");
    let key = SessionKey::local("plain", "ag-ui-resume-stopped");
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
        rx.close();
        drop(reply);
    });
    let body = serde_json::to_vec(&json!({
        "threadId": Uuid::new_v4(),
        "runId": "resume",
        "state": {},
        "messages": [],
        "tools": [],
        "context": [],
        "forwardedProps": {},
        "resume": [{
            "interruptId": "tool-1",
            "status": "resolved",
            "payload": {"approved": true}
        }]
    }))
    .unwrap();
    let outcome = run_body(&config, &registry, "ag-ui-resume-stopped", &body).await;
    assert!(
        matches!(outcome, Err(AgUiError::Unavailable(_))),
        "{outcome:?}"
    );
    actor.await.unwrap();
}

/// An actor that retires while admitting the prompt rejects it; that is the
/// same retryable 503 as any other retirement, not a 409 conflict.
#[tokio::test]
async fn ag_ui_prompt_rejected_by_retiring_actor_is_unavailable() {
    let sandbox = TestConfigSandbox::new();
    sandbox.write_agent("plain", "You are plain.");
    let key = SessionKey::local("plain", "ag-ui-retired-admission");
    let (handle, mut rx) = fake_handle(1);
    let (config, registry) = registry_with(&key, handle);
    let actor = tokio::spawn(async move {
        let Some(SessionCommand::Subscribe { reply }) = rx.recv().await else {
            panic!("run must subscribe first");
        };
        let _ = reply.send(subscription(None));
        let Some(SessionCommand::Prompt { reply, .. }) = rx.recv().await else {
            panic!("run must prompt");
        };
        rx.close();
        let _ = reply.send(PromptResult::Rejected {
            reason: "Session identity lost".into(),
        });
    });
    let outcome = run(&config, &registry, "ag-ui-retired-admission").await;
    assert!(
        matches!(outcome, Err(AgUiError::Unavailable(_))),
        "{outcome:?}"
    );
    actor.await.unwrap();
}
