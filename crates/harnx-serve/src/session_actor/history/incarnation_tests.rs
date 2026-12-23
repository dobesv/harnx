use super::*;
use crate::test_support::TestConfigSandbox;
use harnx_runtime::{
    nats_session_log::{stream_name_for_session, NatsSessionLog, ObserverIdentityLost},
    nats_session_metadata::{SessionInitializer, SessionMetadata, SessionMetadataStore},
    session_log_layout::SessionLogLayout,
};

struct Fixture {
    actor: SessionActor,
    handle: SessionHandle,
    store: SessionMetadataStore,
    js: async_nats::jetstream::Context,
    log: NatsSessionLog,
    registry: SessionRegistry,
    config: Config,
    _sandbox: TestConfigSandbox,
    _nats: harnx_test_bins::NatsServerHandle,
}

async fn fixture() -> Fixture {
    fixture_with(None).await
}

/// A session on the legacy layout, for tests that delete the session's own
/// stream under an unchanged record.
async fn legacy_fixture() -> Fixture {
    fixture_with(Some(SessionLogLayout::Legacy)).await
}

async fn fixture_with(layout: Option<SessionLogLayout>) -> Fixture {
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
    let mut initializer = SessionInitializer::named("plain", Default::default());
    if let Some(layout) = layout {
        initializer = initializer.with_log_layout(layout).unwrap();
    }
    store
        .create(&SessionMetadata::new("reused", initializer))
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
            base_config: config.clone(),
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
        registry,
        config,
        _sandbox: sandbox,
        _nats: nats,
    }
}

/// The bucket key holding a session's metadata record.
fn record_key(key: &SessionKey) -> String {
    format!("sessions/{}/meta", key.storage_key())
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
    let mut f = legacy_fixture().await;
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
    // A cohort log shares its stream with other sessions, so it is lost the
    // way the product loses it: deleting the session closes its location,
    // purges its entries and removes its record, and the observer then
    // reports the session missing.
    harnx_runtime::nats_admin::delete_remote_session(&f.config, "r2", "plain", "reused")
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
        .put(record_key(&f.actor.key), "Not Found".into())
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
    f.actor.answer_subscribe(reply, &mut sleep, None).await;
    let subscription = response.await.unwrap();
    assert!(subscription.observer_error.is_some());
    assert!(subscription.observer.is_none());
    assert_eq!(subscription.state, SessionState::Idle);
    assert_retired(&f);
}

/// Corrupt the metadata record so validation fails without proving loss.
async fn make_identity_unconfirmable(f: &Fixture) {
    f.store
        .kv_store()
        .put(record_key(&f.actor.key), "Not Found".into())
        .await
        .unwrap();
}

#[tokio::test]
async fn nats_get_with_unconfirmed_identity_fails_closed() {
    let mut f = fixture().await;
    make_identity_unconfirmable(&f).await;
    let (reply, response) = tokio::sync::oneshot::channel();
    f.actor.answer_get(reply, None).await;
    // The cached AwaitingApproval may belong to a previous owner: no reply,
    // so the route answers 503 instead of serving it.
    assert!(response.await.is_err());
    assert!(!f.actor.identity_lost);
    assert!(!f.handle.tx.is_closed());
}

#[tokio::test]
async fn nats_get_on_recreated_identity_answers_retired_state() {
    let mut f = fixture().await;
    f.store
        .purge_session_prefix(&f.actor.key.storage_key())
        .await
        .unwrap();
    let (reply, response) = tokio::sync::oneshot::channel();
    f.actor.answer_get(reply, None).await;
    let info = response.await.unwrap();
    assert_eq!(info.state, SessionState::Idle);
    assert_retired(&f);
}

#[tokio::test]
async fn nats_session_get_route_returns_503_when_actor_withholds_state() {
    let f = fixture().await;
    let key = f.actor.key.clone();
    // Stand-in for an actor that cannot confirm identity: it drops the reply.
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    f.registry
        .insert_handle_for_tests(key.clone(), SessionHandle { tx, actor_id: 99 });
    let actor = tokio::spawn(async move {
        let Some(SessionCommand::Get { reply }) = rx.recv().await else {
            panic!("expected a Get");
        };
        drop(reply);
        rx
    });
    let (status, body) = route_get(&f.config, &f.registry, key, None).await;
    assert_eq!(status, http::StatusCode::SERVICE_UNAVAILABLE);
    assert!(!body.contains("\"result\""), "{body}");
    assert!(!body.contains("private challenge"), "{body}");
    drop(
        tokio::time::timeout(Duration::from_secs(30), actor)
            .await
            .unwrap()
            .unwrap(),
    );
}

async fn route_get(
    config: &Config,
    registry: &SessionRegistry,
    key: SessionKey,
    authorized_incarnation: Option<chrono::DateTime<chrono::Utc>>,
) -> (http::StatusCode, String) {
    let get = crate::ag_ui_rpc::SessionGet {
        key,
        persistence: crate::ag_ui_rpc::PersistenceKind::Nats,
        authorized_incarnation,
    };
    let response = crate::ag_ui_rpc::handle_get(serde_json::json!(1), config, registry, get)
        .await
        .unwrap();
    let status = response.status();
    let body = http_body_util::BodyExt::collect(response.into_body())
        .await
        .unwrap()
        .to_bytes();
    (status, String::from_utf8_lossy(&body).into_owned())
}

/// `session/get` answers only from the incarnation the access guard
/// authorized; any other one may belong to another owner. This covers a
/// fresh actor (the guard-to-read race) and a cached one.
#[tokio::test]
async fn nats_session_get_route_answers_only_the_authorized_incarnation() {
    let f = fixture().await;
    let key = f.actor.key.clone();
    let created_at = f
        .store
        .get(&key.storage_key())
        .await
        .unwrap()
        .unwrap()
        .metadata
        .created_at;
    let registry = SessionRegistry::new(f.config.clone());
    let other = created_at - chrono::Duration::seconds(1);
    let (status, body) = route_get(&f.config, &registry, key.clone(), Some(other)).await;
    assert_eq!(status, http::StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert!(
        body.contains(crate::ag_ui_rpc::INCARNATION_CHANGED),
        "{body}"
    );
    assert!(!body.contains("\"result\""), "{body}");

    let (status, body) = route_get(&f.config, &registry, key.clone(), Some(created_at)).await;
    assert_eq!(status, http::StatusCode::OK, "{body}");
    let (status, body) = route_get(&f.config, &registry, key, Some(other)).await;
    assert_eq!(status, http::StatusCode::SERVICE_UNAVAILABLE, "{body}");
}

/// Warnings logged by this test's process.
struct Warnings(std::sync::Mutex<Vec<String>>);
static WARNINGS: Warnings = Warnings(std::sync::Mutex::new(Vec::new()));

impl log::Log for Warnings {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= log::Level::Warn
    }
    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            self.0.lock().unwrap().push(record.args().to_string());
        }
    }
    fn flush(&self) {}
}

/// A guarded attach whose first load fails can't confirm the incarnation, so
/// the client gets the 503 for that. The cause is in the server's log, and
/// the same actor attaches once the read works again.
#[tokio::test]
async fn nats_failed_first_load_of_guarded_attach_is_logged_and_retryable() {
    let f = fixture().await;
    log::set_logger(&WARNINGS).expect("nextest isolates logger per test");
    log::set_max_level(log::LevelFilter::Warn);
    let key = f.actor.key.clone();
    let record_key = record_key(&key);
    let record = f.store.kv_store().get(&record_key).await.unwrap().unwrap();
    let authorized = f.actor.attached_incarnation();
    let registry = SessionRegistry::new(f.config.clone());
    let attach = || crate::ag_ui::actor_calls::subscribe_current(&registry, &key, authorized);

    make_identity_unconfirmable(&f).await;
    let Err(error) = attach().await else {
        panic!("an unconfirmed incarnation must not attach");
    };
    assert_eq!(
        error,
        crate::ag_ui::AgUiError::Unavailable(crate::ag_ui_rpc::INCARNATION_CHANGED.into())
    );
    let warnings = std::mem::take(&mut *WARNINGS.0.lock().unwrap());
    let cause = f.store.get(&key.storage_key()).await.unwrap_err();
    assert!(
        warnings
            .iter()
            .any(|warning| warning.contains("plain/reused")
                && warning.contains(&format!("{cause:#}"))),
        "no warning names the session and the cause: {warnings:?}"
    );

    f.store.kv_store().put(&record_key, record).await.unwrap();
    let (_, subscription) = attach().await.unwrap();
    assert_eq!(
        subscription
            .observer
            .as_deref()
            .map(LocalObserver::incarnation),
        authorized
    );
}

#[tokio::test]
async fn nats_prompt_on_recreated_identity_retires_actor() {
    let mut f = fixture().await;
    f.store
        .purge_session_prefix(&f.actor.key.storage_key())
        .await
        .unwrap();
    let sleep = tokio::time::sleep(Duration::from_secs(60));
    tokio::pin!(sleep);
    let result = f
        .actor
        .handle_prompt("hello".into(), SessionPromptOptions::default(), &mut sleep)
        .await;
    assert!(
        matches!(result, PromptResult::Rejected { .. }),
        "{result:?}"
    );
    assert_retired(&f);
}

#[tokio::test]
async fn nats_interrupt_on_recreated_identity_retires_actor() {
    let mut f = fixture().await;
    f.store
        .purge_session_prefix(&f.actor.key.storage_key())
        .await
        .unwrap();
    let error = f.actor.append_interrupt().await.unwrap_err();
    assert!(error.is::<ObserverIdentityLost>(), "{error:#}");
    assert_retired(&f);
}

#[tokio::test]
async fn nats_prompt_with_unconfirmed_identity_keeps_actor() {
    let mut f = fixture().await;
    make_identity_unconfirmable(&f).await;
    let sleep = tokio::time::sleep(Duration::from_secs(60));
    tokio::pin!(sleep);
    let result = f
        .actor
        .handle_prompt("hello".into(), SessionPromptOptions::default(), &mut sleep)
        .await;
    assert!(
        matches!(result, PromptResult::Rejected { .. }),
        "{result:?}"
    );
    assert!(!f.actor.identity_lost);
    assert!(!f.handle.tx.is_closed());
}
