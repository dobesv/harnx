//! `handle_run_done` on an actor whose session was deleted and recreated:
//! the in-flight run settles, but nothing for the old incarnation continues.

use super::*;

struct Retired {
    actor: SessionActor,
    registry: SessionMap,
    events: crate::local_events::LocalEventReceiver,
    _sandbox: crate::test_support::TestConfigSandbox,
}

/// An actor with a run in flight, a queued prompt and no identity, plus the
/// completion message of that run carrying `result`.
async fn retired_with_run(
    result: anyhow::Result<harnx_runtime::LoopResult>,
) -> (Retired, RunFinished) {
    let sandbox = crate::test_support::TestConfigSandbox::new();
    sandbox.write_agent("plain", "Retired.");
    assert!(
        crate::test_support::ensure_test_nats().await,
        "run settlement reads history from real NATS"
    );
    let registry = SessionMap::default();
    let (mut actor, _handle) = make_session_actor(
        SessionKey::local("plain", "retired-run"),
        registry.clone(),
        Duration::from_secs(60),
        SessionActorConfig {
            base_config: load_base_config_for_tests(),
            call_fn: None,
            local_worker: Arc::new(tokio::sync::Mutex::new(None)),
        },
    );
    let run_id = RunId::random();
    actor.active_run = Some(ActiveRun {
        run_id: run_id.clone(),
        started_at: Utc::now(),
        abort_signal: create_abort_signal(),
        inject_tx: None,
    });
    // Retirement already reset the state to Idle while the run kept going.
    actor.state = SessionState::Idle;
    actor.following_external = true;
    actor.pending.push_back(PendingPrompt {
        text: "queued for the old incarnation".into(),
        options: Default::default(),
    });
    actor.identity_lost = true;
    let events = actor.broadcast_tx.subscribe();
    let done = RunFinished {
        handoff: handoff::HandoffPreparation::new(
            actor.actor_config.base_config.clone(),
            registry.clone(),
        ),
        limits: None,
        run_id,
        result,
        sink: Arc::new(BroadcastEventSender::new(
            actor.broadcast_tx.clone(),
            MessageId::random(),
            SessionEventContext::new(Arc::new(ConfigLock::new(
                actor.actor_config.base_config.clone(),
            ))),
        )),
        thread_id: derive_thread_id(&actor.key.session),
        attachment_refs: Vec::new(),
    };
    (
        Retired {
            actor,
            registry,
            events,
            _sandbox: sandbox,
        },
        done,
    )
}

async fn settle(retired: &mut Retired, done: RunFinished) {
    let reap_sleep = tokio::time::sleep(Duration::from_secs(60));
    tokio::pin!(reap_sleep);
    retired.actor.handle_run_done(done, &mut reap_sleep).await;
}

fn drain(events: &mut crate::local_events::LocalEventReceiver) -> Vec<Event> {
    std::iter::from_fn(|| events.try_recv().ok()).collect()
}

fn assert_nothing_continues(retired: &Retired) {
    let actor = &retired.actor;
    assert!(actor.active_run.is_none(), "the run slot is released");
    assert!(actor.run_done_task.is_none());
    assert!(!actor.following_external);
    assert_eq!(actor.state, SessionState::Idle);
    assert_eq!(actor.pending.len(), 1, "the queued prompt is not started");
    assert!(
        actor.reap_deadline.is_none(),
        "a retired actor is not re-armed for reaping"
    );
}

#[tokio::test]
async fn nats_retired_actor_settles_a_completed_run_without_replaying_pending() {
    let (mut retired, done) = retired_with_run(Ok(harnx_runtime::LoopResult::Completed)).await;
    settle(&mut retired, done).await;
    let events = drain(&mut retired.events);
    assert!(
        events.iter().any(|e| matches!(e, Event::RunFinished(_))),
        "{events:?}"
    );
    assert!(!events.iter().any(|e| matches!(e, Event::RunStarted(_))));
    assert_nothing_continues(&retired);
}

#[tokio::test]
async fn nats_retired_actor_reports_a_failed_run_and_stays_retired() {
    let (mut retired, done) = retired_with_run(Err(anyhow::anyhow!("worker stopped"))).await;
    settle(&mut retired, done).await;
    let events = drain(&mut retired.events);
    let errors: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            Event::RunError(error) => Some(error.message.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(errors, ["worker stopped"]);
    assert!(!events.iter().any(|e| matches!(e, Event::RunStarted(_))));
    assert_nothing_continues(&retired);
}

#[tokio::test]
async fn nats_retired_actor_does_not_dispatch_a_requested_handoff() {
    let (mut retired, done) = retired_with_run(Ok(harnx_runtime::LoopResult::HandoffRequested {
        agent: "target-agent".into(),
        session_id: Some("handoff-target".into()),
        prompt: "continue elsewhere".into(),
        tool_call_id: Some("call-1".into()),
    }))
    .await;
    settle(&mut retired, done).await;
    let events = drain(&mut retired.events);
    assert!(
        events.iter().any(|e| matches!(e, Event::RunFinished(_))),
        "{events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, Event::Custom(c) if c.name == "session_handoff")),
        "{events:?}"
    );
    assert!(!retired
        .registry
        .contains_key(&SessionKey::local("target-agent", "handoff-target")));
    assert_nothing_continues(&retired);
}

#[tokio::test]
async fn nats_retired_actor_ignores_completion_of_a_run_it_no_longer_owns() {
    let (mut retired, mut done) = retired_with_run(Ok(harnx_runtime::LoopResult::Completed)).await;
    done.run_id = RunId::random();
    settle(&mut retired, done).await;
    assert!(retired.actor.active_run.is_some());
    assert!(drain(&mut retired.events).is_empty());
}
