use super::*;
use crate::test_support::TestConfigSandbox;
use harnx_core::session::{Session, SessionLogEntry};

fn loaded_with_projection_error(
    control: SessionLogEntry,
    worker_active: bool,
) -> crate::LoadedNatsSession {
    let mut entries = crate::transcript_snapshot::tests::fixture(3);
    // Unknown transcript rows fail projection, not raw control discovery.
    entries[0].1 = SessionLogEntry::Unknown;
    entries.push((4, control));
    plain_session(
        Session {
            tokens: 123,
            replay_warnings: vec!["existing replay warning".into()],
            ..Default::default()
        },
        entries,
        worker_active,
    )
}

fn plain_session(
    session: Session,
    entries: Vec<(u64, SessionLogEntry)>,
    worker_active: bool,
) -> crate::LoadedNatsSession {
    crate::LoadedNatsSession {
        session,
        entries,
        base_session: Session {
            agent_name: Some("plain".into()),
            ..Default::default()
        },
        worker_active,
        pending_prompt_admitted_at: None,
    }
}

fn actor(config: Config) -> (SessionActor, SessionHandle) {
    make_session_actor(
        SessionKey::local("plain", "projection-failure"),
        Default::default(),
        Duration::from_secs(30),
        SessionActorConfig {
            base_config: config,
            call_fn: None,
            local_worker: Arc::new(Mutex::new(None)),
        },
    )
}

#[tokio::test]
async fn late_admission_identity_loss_closes_the_mailbox_before_rejection() {
    let (mut actor, handle) = actor(Config::default());
    let ordinary = actor
        .reject_admission(anyhow::anyhow!("invalid input"))
        .await;
    assert!(matches!(ordinary, PromptResult::Rejected { .. }));
    assert!(!handle.tx.is_closed());

    let lost = actor
        .reject_admission(ObserverIdentityLost::SessionChanged.into())
        .await;
    assert!(matches!(lost, PromptResult::Rejected { .. }));
    assert!(handle.tx.is_closed());
}

struct LoadedActor {
    actor: SessionActor,
    _server: harnx_test_bins::NatsServerHandle,
}
impl std::ops::Deref for LoadedActor {
    type Target = SessionActor;
    fn deref(&self) -> &SessionActor {
        &self.actor
    }
}
impl std::ops::DerefMut for LoadedActor {
    fn deref_mut(&mut self) -> &mut SessionActor {
        &mut self.actor
    }
}

async fn actor_after_load(loaded: crate::LoadedNatsSession) -> LoadedActor {
    use harnx_runtime::{
        nats_session_log::{DurableObserver, NatsSessionLog},
        nats_session_metadata::{SessionInitializer, SessionMetadata, SessionMetadataStore},
        observer_replay::ReplayPlan,
    };
    harnx_core::require_nextest();
    let server = harnx_test_bins::spawn_nats_server()
        .await
        .unwrap()
        .expect("T4 requires real NATS");
    let js = async_nats::jetstream::new(async_nats::connect(server.url()).await.unwrap());
    let store = SessionMetadataStore::ensure(&js, 1).await.unwrap();
    let metadata = SessionMetadata::new(
        "projection-failure",
        SessionInitializer::named("plain", Default::default()),
    );
    store.create(&metadata).await.unwrap();
    let log = NatsSessionLog::new_with_replicas(js, metadata.storage_key(), 1);
    for (_, entry) in &loaded.entries {
        log.append_event_async(entry).await.unwrap();
    }
    let mut reader = DurableObserver::new(log, store, metadata.created_at);
    let mut replay = ReplayPlan::scan(reader.capture_cut().await.unwrap())
        .await
        .unwrap();
    let layout_error = replay.resolve_layout().await.err();
    let observer = Arc::new(
        LocalObserver::from_replay(
            Arc::new(replay),
            loaded.base_session,
            loaded.worker_active,
            loaded.pending_prompt_admitted_at,
            layout_error,
        )
        .await
        .unwrap(),
    );
    let sandbox = TestConfigSandbox::new();
    let (mut actor, _) = actor(sandbox.config());
    actor.state = observer
        .state(actor.lease_acquisition_timeout())
        .await
        .unwrap();
    actor.worker_active = observer.worker_active;
    actor.history_warnings = observer.warnings("projection-failure");
    actor.observer = Some(observer);
    LoadedActor {
        actor,
        _server: server,
    }
}

fn assert_presentation_warning(actor: &SessionActor) {
    let observer = actor.observer.as_ref().unwrap();
    assert!(observer.source().is_err());
    assert!(actor
        .history_warnings
        .iter()
        .any(|warning| warning.starts_with("Failed to build session transcript:")));
}

async fn assert_preserved_fields(actor: &SessionActor, entries: &[(u64, SessionLogEntry)]) {
    let observer = actor.observer.as_ref().unwrap();
    assert_eq!(observer.materialize_entries().await.unwrap(), entries);
    assert_eq!(observer.base.agent_name.as_deref(), Some("plain"));
}

#[tokio::test]
async fn projection_failure_preserves_pending_approval_and_worker_lease() {
    let loaded = loaded_with_projection_error(
        SessionLogEntry::HitlApprovalRequested {
            tool_call_id: "approval".into(),
            summary: "confirm".into(),
            fence_token: 1,
        },
        true,
    );
    let entries = loaded.entries.clone();
    let actor = actor_after_load(loaded).await;
    assert!(matches!(actor.state, SessionState::AwaitingApproval { .. }));
    assert!(actor.worker_active);
    assert_preserved_fields(&actor, &entries).await;
    assert_presentation_warning(&actor);
}

#[tokio::test]
async fn projection_failure_preserves_durable_cancel() {
    let loaded = loaded_with_projection_error(
        SessionLogEntry::cancel_request("stop".into(), "test".into()),
        false,
    );
    let entries = loaded.entries.clone();
    let actor = actor_after_load(loaded).await;
    assert_eq!(actor.state, SessionState::Interrupted { cancel_seq: 4 });
    assert!(!actor.worker_active);
    assert_preserved_fields(&actor, &entries).await;
    assert_presentation_warning(&actor);
}

#[tokio::test]
async fn session_get_reports_how_the_last_turn_ended() {
    // The fixture's first turn completed at seq 3; the next prompt's turn fails.
    let mut entries = crate::transcript_snapshot::tests::fixture(3);
    entries.push((
        4,
        SessionLogEntry::Message {
            id: Some("second-prompt".into()),
            role: harnx_core::message::MessageRole::User,
            content: harnx_core::message::MessageContent::Text("Try again.".into()),
            timestamp: None,
            fence_token: None,
        },
    ));
    entries.push((
        5,
        SessionLogEntry::Error {
            message: "provider returned 500".into(),
            fence_token: 1,
            timestamp: None,
        },
    ));
    let actor = actor_after_load(plain_session(Session::default(), entries, false)).await;
    // An idle state alone can't tell this turn from one that finished.
    assert_eq!(actor.state, SessionState::Idle);
    let result = crate::ag_ui_rpc::session_get_result(&actor.session_info().await, "nats");
    assert_eq!(
        result["last_turn"],
        serde_json::json!({ "seq": 5, "outcome": "error", "message": "provider returned 500" })
    );
}

/// A durable read whose prompt has been waiting well past every worker
/// deadline, with no lease to cover it.
fn stalled_session(
    entries: Vec<(u64, SessionLogEntry)>,
    admitted_at: chrono::DateTime<chrono::Utc>,
) -> crate::LoadedNatsSession {
    crate::LoadedNatsSession {
        pending_prompt_admitted_at: Some(admitted_at),
        ..plain_session(Session::default(), entries, false)
    }
}

fn user_prompt_entry(timestamp: Option<chrono::DateTime<chrono::Utc>>) -> SessionLogEntry {
    SessionLogEntry::Message {
        id: Some("never-answered".into()),
        role: harnx_core::message::MessageRole::User,
        content: harnx_core::message::MessageContent::Text("wait for a worker".into()),
        timestamp,
        fence_token: None,
    }
}

fn worker_entry(timestamp: Option<chrono::DateTime<chrono::Utc>>) -> SessionLogEntry {
    SessionLogEntry::ToolCalls {
        text: "half a turn".into(),
        thought: None,
        calls: vec![],
        timestamp,
        fence_token: Some(7),
    }
}

#[tokio::test]
async fn unclaimed_prompt_past_acquisition_timeout_reports_stalled() {
    // Admitted far before the default 60s first-claim budget, never claimed.
    let admitted_at = chrono::Utc::now() - chrono::Duration::hours(2);
    let actor = actor_after_load(stalled_session(
        vec![(1, user_prompt_entry(None))],
        admitted_at,
    ))
    .await;
    assert_eq!(
        actor.state,
        SessionState::Stalled {
            prompt_seq: 1,
            reason: StallReason::Unclaimed
        }
    );
    let result = crate::ag_ui_rpc::session_get_result(&actor.session_info().await, "nats");
    assert_eq!(
        result["state"],
        serde_json::json!({ "status": "stalled", "reason": "unclaimed", "prompt_seq": 1 })
    );
    // Recovery stays open: the stalled turn is not a running one, but new
    // input and cancellation both remain admissible.
    assert_eq!(result["canPrompt"], true);
    assert_eq!(result["canCancel"], true);
}

#[tokio::test]
async fn lease_over_a_pending_prompt_keeps_it_running() {
    let admitted_at = chrono::Utc::now() - chrono::Duration::hours(2);
    let mut loaded = stalled_session(vec![(1, user_prompt_entry(None))], admitted_at);
    loaded.worker_active = true;
    let actor = actor_after_load(loaded).await;
    assert_eq!(actor.state, SessionState::Pending);
}

#[tokio::test]
async fn lost_worker_past_grace_reports_stalled() {
    let written_at = chrono::Utc::now() - chrono::Duration::hours(2);
    let actor = actor_after_load(stalled_session(
        vec![
            (1, user_prompt_entry(None)),
            (2, worker_entry(Some(written_at))),
        ],
        written_at,
    ))
    .await;
    assert_eq!(
        actor.state,
        SessionState::Stalled {
            prompt_seq: 1,
            reason: StallReason::WorkerLost
        }
    );
}

#[tokio::test]
async fn recent_worker_write_keeps_the_turn_running() {
    let now = chrono::Utc::now();
    let actor = actor_after_load(stalled_session(
        vec![(1, user_prompt_entry(None)), (2, worker_entry(Some(now)))],
        now,
    ))
    .await;
    assert_eq!(actor.state, SessionState::Pending);
}

#[tokio::test]
async fn approval_gate_is_not_a_stall() {
    // A turn parked at an approval gate waits on a human decision, not a
    // worker; the gate outranks any stall refinement.
    let admitted_at = chrono::Utc::now() - chrono::Duration::hours(2);
    let actor = actor_after_load(stalled_session(
        vec![
            (1, user_prompt_entry(None)),
            (
                2,
                SessionLogEntry::HitlApprovalRequested {
                    tool_call_id: "approval".into(),
                    summary: "confirm".into(),
                    fence_token: 7,
                },
            ),
        ],
        admitted_at,
    ))
    .await;
    assert!(matches!(actor.state, SessionState::AwaitingApproval { .. }));
}

#[tokio::test]
async fn failed_follow_keeps_derived_state_and_broadcasts_run_error() {
    // The replica whose follow failed must report the stalled turn like any
    // other replica would, instead of caching idle (issue #2625).
    let admitted_at = chrono::Utc::now() - chrono::Duration::hours(2);
    let mut actor = actor_after_load(stalled_session(
        vec![(1, user_prompt_entry(None))],
        admitted_at,
    ))
    .await;
    assert_eq!(
        actor.state,
        SessionState::Stalled {
            prompt_seq: 1,
            reason: StallReason::Unclaimed
        }
    );
    let mut events = actor.broadcast_tx.subscribe();
    let config = actor.actor_config.base_config.clone();
    let done = RunFinished {
        handoff: handoff::HandoffPreparation::new(config, Default::default()),
        limits: None,
        run_id: RunId::random(),
        result: Err(anyhow::anyhow!("worker stopped without answering")),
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
    actor.fail_run(&done, &anyhow::anyhow!("worker stopped without answering"));
    assert_eq!(
        actor.state,
        SessionState::Stalled {
            prompt_seq: 1,
            reason: StallReason::Unclaimed
        }
    );
    let mut saw_run_error = false;
    while let Ok(event) = events.try_recv() {
        if matches!(event, Event::RunError(_)) {
            saw_run_error = true;
        }
    }
    assert!(saw_run_error, "failed run must still broadcast RUN_ERROR");
}
