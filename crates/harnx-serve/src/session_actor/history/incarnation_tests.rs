use super::*;
use crate::test_support::TestConfigSandbox;
use harnx_runtime::{
    nats_session_log::{stream_name_for_session, NatsSessionLog, ObserverIdentityLost},
    nats_session_metadata::{SessionInitializer, SessionMetadata, SessionMetadataStore},
};

struct Fixture {
    actor: SessionActor,
    handle: SessionHandle,
    store: SessionMetadataStore,
    js: async_nats::jetstream::Context,
    log: NatsSessionLog,
    _sandbox: TestConfigSandbox,
    _nats: harnx_test_bins::NatsServerHandle,
}

async fn fixture() -> Fixture {
    harnx_core::require_nextest();
    let nats = harnx_test_bins::spawn_nats_server()
        .await
        .unwrap()
        .expect("R2 requires real NATS");
    let sandbox = TestConfigSandbox::new();
    sandbox.write_agent("plain", "Observe state.");
    sandbox.write_nats_server("r2", &format!("url: {}\n", nats.url()));
    let config = sandbox.config();
    let js = config.nats_jetstream("r2").await.unwrap();
    let store = SessionMetadataStore::ensure(&js, 1).await.unwrap();
    store
        .create(&SessionMetadata::new(
            "reused",
            SessionInitializer::named("plain", Default::default()),
        ))
        .await
        .unwrap();
    let key = SessionKey::new(ResolvedAgentTarget::new("plain", "r2"), "reused");
    let log = NatsSessionLog::new(js.clone(), key.storage_key()).with_replicas(1);
    log.append_event_async(
        &harnx_core::session::SessionLogEntry::HitlApprovalRequested {
            tool_call_id: "old-approval".into(),
            summary: "private challenge".into(),
            fence_token: 1,
        },
    )
    .await
    .unwrap();
    let registry = SessionRegistry::new(config.clone());
    let (mut actor, handle) = make_session_actor(
        key.clone(),
        registry.map.clone(),
        Duration::from_secs(30),
        SessionActorConfig {
            base_config: config,
            call_fn: None,
            local_worker: Arc::new(Mutex::new(None)),
        },
    );
    registry.map.insert(key, handle.clone());
    actor.refresh_history_snapshot().await;
    assert!(matches!(actor.state, SessionState::AwaitingApproval { .. }));
    Fixture {
        actor,
        handle,
        store,
        js,
        log,
        _sandbox: sandbox,
        _nats: nats,
    }
}

fn assert_retired(f: &Fixture) {
    assert!(f.actor.identity_lost);
    assert!(f.actor.observer.is_none());
    assert_eq!(f.actor.state, SessionState::Idle);
    assert!(!f.actor.worker_active);
    assert!(f.handle.tx.is_closed());
    assert!(!f.actor.registry.contains_key(&f.actor.key));
}

#[tokio::test]
async fn nats_confirmed_metadata_absence_retires_cached_approval() {
    let mut f = fixture().await;
    f.store
        .purge_session_prefix(&f.actor.key.storage_key())
        .await
        .unwrap();
    let error = f
        .actor
        .observer
        .as_ref()
        .unwrap()
        .replay
        .cut()
        .validate()
        .await
        .unwrap_err();
    assert!(error.is::<ObserverIdentityLost>());
    f.actor.refresh_history_snapshot().await;
    assert_retired(&f);
    assert!(
        !crate::ag_ui_rpc::session_get_result(&f.actor.session_info().await, "nats")
            .to_string()
            .contains("private challenge")
    );
}

#[tokio::test]
async fn nats_stream_recreation_without_metadata_change_retires_actor() {
    let mut f = fixture().await;
    f.js.delete_stream(stream_name_for_session(&f.actor.key.storage_key()))
        .await
        .unwrap();
    f.log
        .append_event_async(&harnx_core::session::SessionLogEntry::Clear)
        .await
        .unwrap();
    f.actor.refresh_history_snapshot().await;
    assert_retired(&f);
}

#[tokio::test]
async fn nats_confirmed_stream_absence_retires_actor_without_aborting_active_run() {
    let mut f = fixture().await;
    let abort = create_abort_signal();
    f.actor.active_run = Some(ActiveRun {
        run_id: RunId::random(),
        started_at: chrono::Utc::now(),
        abort_signal: abort.clone(),
        inject_tx: None,
    });
    let (release, released) = tokio::sync::oneshot::channel();
    let (finished, finish) = tokio::sync::oneshot::channel();
    f.actor.run_done_task = Some(AbortOnDropHandle::new(tokio::spawn(async move {
        released.await.unwrap();
        let _ = finished.send(());
    })));
    f.js.delete_stream(stream_name_for_session(&f.actor.key.storage_key()))
        .await
        .unwrap();
    f.actor.refresh_history_snapshot().await;
    assert_retired(&f);
    assert!(f.actor.active_run.is_some());
    assert!(
        !abort.aborted(),
        "identity retirement must not cancel execution"
    );
    assert!(f.actor.run_done_task.is_some());
    release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(10), finish)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn nats_transient_read_failure_preserves_cached_state_and_actor() {
    let mut f = fixture().await;
    let state = f.actor.state.clone();
    let observer = f.actor.observer.clone().unwrap();
    // Undecodable metadata is a storage failure, not confirmed absence. Even
    // error text saying "Not Found" must not trigger identity classification.
    f.store
        .kv_store()
        .put(
            format!("sessions/{}/meta", f.actor.key.storage_key()),
            "Not Found".into(),
        )
        .await
        .unwrap();
    f.actor.refresh_history_snapshot().await;
    assert!(!f.actor.identity_lost);
    assert_eq!(f.actor.state, state);
    assert!(Arc::ptr_eq(f.actor.observer.as_ref().unwrap(), &observer));
    assert!(!f.handle.tx.is_closed());
    assert!(f.actor.registry.contains_key(&f.actor.key));
    assert!(!f.actor.history_warnings.is_empty());
}

#[tokio::test]
async fn nats_subscribe_on_recreated_identity_rejects_stale_attachment() {
    let mut f = fixture().await;
    f.store
        .purge_session_prefix(&f.actor.key.storage_key())
        .await
        .unwrap();
    f.store
        .create(&SessionMetadata::new(
            "reused",
            SessionInitializer::named("plain", Default::default()).with_user_id("new-owner"),
        ))
        .await
        .unwrap();
    let (reply, response) = tokio::sync::oneshot::channel();
    let sleep = tokio::time::sleep(Duration::from_secs(60));
    tokio::pin!(sleep);
    f.actor.answer_subscribe(reply, &mut sleep).await;
    let subscription = response.await.unwrap();
    assert!(subscription.observer_error.is_some());
    assert!(subscription.observer.is_none());
    assert_eq!(subscription.state, SessionState::Idle);
    assert_retired(&f);
}
