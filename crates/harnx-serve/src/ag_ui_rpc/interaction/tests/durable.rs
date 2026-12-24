use super::*;
use crate::ag_ui_rpc::{handle_ag_ui_rpc_bytes, PersistenceKind};
use crate::session_actor::{SessionKey, SessionRegistry};
use crate::{ag_ui_interactions, test_support::TestConfigSandbox};
use bytes::Bytes;
use harnx_core::session::SessionLogEntry;
use harnx_runtime::{
    config::Config,
    interactions::accept_interaction_response,
    nats_lease::{NatsLeaseAcquireParams, NatsLeaseConfig, NatsSessionLease},
    nats_session_log::NatsSessionLog,
    nats_session_metadata::{SessionMetadata, SessionMetadataStore},
    nats_worker::{control_subject, ControlCommand, NatsSessionLogBackend},
    SessionInitializer,
};
use http::Method;
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio_stream::StreamExt;
use tokio_util::task::AbortOnDropHandle;

async fn remote_config(sandbox: &TestConfigSandbox) -> Config {
    sandbox.write_agent("plain", "You are plain.");
    assert!(
        crate::test_support::ensure_test_nats().await,
        "NATS required"
    );
    let server = harnx_runtime::config::resolve_local_nats_server_config()
        .await
        .unwrap();
    sandbox.write_nats_server("shared", &format!(
        "url: {}\ntoken: {}\nagents:\n  - name: plain\n    description: Interaction test agent\n    role: assistant\n",
        serde_json::to_string(&server.url).unwrap(), serde_json::to_string(&server.token).unwrap(),
    ));
    sandbox.config()
}

/// Apply one interaction command as the lease holder does and reply to it.
async fn answer_control(
    client: &async_nats::Client,
    backend: &NatsSessionLogBackend,
    lease: &Arc<NatsSessionLease>,
    message: async_nats::Message,
) {
    let ControlCommand::InteractionResponse {
        interaction_id,
        request_seq,
        response,
    } = ControlCommand::from_bytes(&message.payload).unwrap()
    else {
        panic!("unexpected command");
    };
    let result =
        accept_interaction_response(backend, lease, &interaction_id, request_seq, &response)
            .await
            .unwrap();
    client
        .publish(
            message.reply.unwrap(),
            serde_json::to_vec(&result).unwrap().into(),
        )
        .await
        .unwrap();
}

struct Fixture {
    config: Config,
    registry: SessionRegistry,
    log: NatsSessionLog,
    lease: Arc<NatsSessionLease>,
    agent_ref: &'static str,
    /// Leaves the next command unanswered until its sender has given up on
    /// the reply and sent it again, like a worker on an overloaded machine.
    answer_after_resend: Arc<AtomicBool>,
    _control: AbortOnDropHandle<()>,
}

impl Fixture {
    async fn new(sandbox: &TestConfigSandbox) -> Self {
        Self::with_cluster(sandbox, "shared").await
    }

    async fn with_cluster(sandbox: &TestConfigSandbox, cluster: &str) -> Self {
        let config = remote_config(sandbox).await;
        let client = config.nats_client(cluster).await.unwrap();
        let js = config.nats_jetstream(cluster).await.unwrap();
        let mut scoped = config.clone();
        scoped.use_agent_by_name("plain").unwrap();
        let metadata = SessionMetadataStore::ensure(&js, 1).await.unwrap();
        metadata
            .create(&SessionMetadata::new(
                "interaction-rpc",
                SessionInitializer::from_config(&scoped).unwrap(),
            ))
            .await
            .unwrap();
        let key = harnx_core::session_identity::session_key(Some("plain"), "interaction-rpc");
        let log = NatsSessionLog::new(js.clone(), key.clone()).with_replicas(1);
        for (expected, entry) in ag_ui_interactions::tests::entries() {
            assert_eq!(log.append_event_async(&entry).await.unwrap(), expected);
        }
        let lease = Arc::new(
            NatsSessionLease::acquire(NatsLeaseAcquireParams {
                jetstream: js.clone(),
                session_id: &key,
                worker_id: "serve-interaction-test".into(),
                generation: 1,
                config: NatsLeaseConfig::default(),
                session_metadata: Some(metadata),
            })
            .await
            .unwrap()
            .expect("lease"),
        );
        let backend = NatsSessionLogBackend::new(js, key.clone(), 1);
        let mut commands = client.subscribe(control_subject(&key)).await.unwrap();
        client.flush().await.unwrap();
        let held = lease.clone();
        let answer_after_resend = Arc::new(AtomicBool::new(false));
        let wait_for_resend = answer_after_resend.clone();
        let control = tokio::spawn(async move {
            while let Some(message) = commands.next().await {
                let resend = if wait_for_resend.swap(false, Ordering::SeqCst) {
                    commands.next().await
                } else {
                    None
                };
                for message in std::iter::once(message).chain(resend) {
                    answer_control(&client, &backend, &held, message).await;
                }
            }
        });
        let registry = SessionRegistry::new(config.clone());
        Self {
            config,
            registry,
            log,
            lease,
            agent_ref: if cluster == harnx_runtime::config::LOCAL_CLUSTER_KEY {
                "plain"
            } else {
                "plain@shared"
            },
            answer_after_resend,
            _control: AbortOnDropHandle::new(control),
        }
    }

    async fn respond(&self, id: &str, seq: u64, action: &str) -> Value {
        self.respond_with_note(id, seq, action, "operator note")
            .await
    }

    async fn respond_with_note(&self, id: &str, seq: u64, action: &str, note: &str) -> Value {
        let request = json!({ "jsonrpc":"2.0", "id":1, "method":"session/interaction_response",
            "params": { "interaction_id":id, "request_seq":seq, "response": {"action":action,"data":{},"note":note} } });
        let response = tokio::time::timeout(
            Duration::from_secs(30),
            handle_ag_ui_rpc_bytes(
                Method::POST,
                self.agent_ref,
                "interaction-rpc",
                Bytes::from(request.to_string()),
                &self.config,
                &self.registry,
                PersistenceKind::Nats,
            ),
        )
        .await
        .expect("bounded RPC")
        .unwrap();
        body(response).await
    }

    async fn pending(&self) -> Option<Value> {
        ag_ui_interactions::pending_value(&self.log.load_events_latest_async().await.unwrap())
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn interaction_rpc_durable_acceptance_approve_deny_idempotency_and_stale_sequence() {
    let _guard = harnx_runtime::client::TestStateGuard::new(None).await;
    let sandbox = TestConfigSandbox::new();
    let fixture = Fixture::new(&sandbox).await;
    assert!(fixture.pending().await.is_none());
    let unready = fixture.respond("first", 3, "approve").await;
    assert_eq!(unready["error"]["data"]["outcome"], "stale");
    fixture
        .log
        .append_event_async(&ag_ui_interactions::tests::ready())
        .await
        .unwrap();
    assert_eq!(fixture.pending().await.unwrap()["interaction_id"], "first");
    let wrong = fixture.respond("first", 4, "approve").await;
    assert_eq!(wrong["error"]["data"]["outcome"], "wrong_sequence");
    let applied = fixture.respond("first", 3, "approve").await;
    assert_eq!(
        applied["result"],
        json!({"applied":true,"outcome":"applied"})
    );
    let retry = fixture.respond("first", 3, "approve").await;
    assert_eq!(
        retry["result"],
        json!({"applied":true,"outcome":"already_applied"})
    );
    assert_recorded_conflicts(&fixture).await;
    assert_eq!(fixture.pending().await.unwrap()["interaction_id"], "second");
    let denied = fixture.respond("second", 4, "deny").await;
    assert_eq!(denied["result"]["outcome"], "applied");
    assert!(fixture.pending().await.is_none());
    let entries = fixture.log.load_events_latest_async().await.unwrap();
    let responses: Vec<_> = entries
        .iter()
        .filter_map(|(_, entry)| match entry {
            SessionLogEntry::InteractionResponse { response, .. } => Some(response),
            _ => None,
        })
        .collect();
    assert_eq!(responses.len(), 2, "retry must not append a second answer");
    assert_eq!(responses[0].action, "approve");
    assert_eq!(responses[1].action, "deny");
    assert_eq!(responses[1].note.as_deref(), Some("operator note"));
    fixture.lease.release().await.unwrap();
}

async fn attach(fixture: &Fixture) -> AppResponse {
    crate::ag_ui::ag_ui_run_with_call_fn(
        &fixture.config,
        &fixture.registry,
        "plain@shared",
        "interaction-rpc",
        br#"{"messages":[]}"#,
        None,
    )
    .await
    .expect("AG-UI attach")
}

async fn stream_events(response: AppResponse) -> Vec<Value> {
    let bytes = tokio::time::timeout(Duration::from_secs(30), response.into_body().collect())
        .await
        .expect("modal boundary must finish attachment")
        .unwrap()
        .to_bytes();
    String::from_utf8(bytes.to_vec())
        .unwrap()
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .filter_map(|data| serde_json::from_str(data).ok())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn interaction_ag_ui_live_stream_and_reconnect_expose_one_ready_request_at_a_time() {
    let _guard = harnx_runtime::client::TestStateGuard::new(None).await;
    let sandbox = TestConfigSandbox::new();
    let fixture = Fixture::new(&sandbox).await;
    // Attach before the manifest. The stream must pick up the durable boundary,
    // even though no advisory notification accompanies this append.
    let response = attach(&fixture).await;
    fixture
        .log
        .append_event_async(&ag_ui_interactions::tests::ready())
        .await
        .unwrap();
    let events = stream_events(response).await;
    let pending: Vec<_> = events
        .iter()
        .filter(|event| event["name"] == "pending_interaction")
        .collect();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0]["value"]["interaction_id"], "first");
    assert_eq!(pending[0]["value"]["request_seq"], 3);
    assert_eq!(pending[0]["value"]["kind"], "confirm");
    assert_eq!(pending[0]["value"]["message"], "Run this tool?");
    assert_eq!(pending[0]["value"]["pending_count"], 1);
    assert_eq!(events.last().unwrap()["type"], "RUN_FINISHED");
    assert!(events.iter().all(|event| event["type"] != "RUN_ERROR"));
    assert_eq!(
        fixture.respond("first", 3, "approve").await["result"]["outcome"],
        "applied"
    );
    let reconnect = stream_events(attach(&fixture).await).await;
    let pending: Vec<_> = reconnect
        .iter()
        .filter(|event| event["name"] == "pending_interaction")
        .collect();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0]["value"]["interaction_id"], "second");
    assert_eq!(pending[0]["value"]["request_seq"], 4);
    assert_eq!(pending[0]["value"]["pending_count"], 0);
    assert_eq!(pending[0]["value"]["kind"], "form");
    fixture.lease.release().await.unwrap();
}

async fn assert_recorded_conflicts(fixture: &Fixture) {
    for (action, note) in [("deny", "operator note"), ("approve", "different note")] {
        let conflict = fixture.respond_with_note("first", 3, action, note).await;
        assert_eq!(conflict["error"]["data"]["outcome"], "conflicting");
        assert_eq!(
            conflict["error"]["data"]["response"],
            json!({
                "action":"approve","data":{},"note":"operator note",
            })
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn local_interaction_conflict_keeps_exact_answer_without_actor_history_payload() {
    let _guard = harnx_runtime::client::TestStateGuard::new(None).await;
    let sandbox = TestConfigSandbox::new();
    let fixture = Fixture::with_cluster(&sandbox, harnx_runtime::config::LOCAL_CLUSTER_KEY).await;
    let marker = "conflict-history-body-not-retained-".repeat(2048);
    for index in 0..32 {
        fixture
            .log
            .append_event_async(&SessionLogEntry::Message {
                id: Some(format!("history-{index}")),
                role: harnx_core::message::MessageRole::Assistant,
                content: harnx_core::message::MessageContent::Text(marker.clone()),
                timestamp: None,
                fence_token: Some(1),
            })
            .await
            .unwrap();
    }
    fixture
        .log
        .append_event_async(&ag_ui_interactions::tests::ready())
        .await
        .unwrap();
    assert_eq!(
        fixture.respond("first", 3, "approve").await["result"]["outcome"],
        "applied"
    );
    assert_recorded_conflicts(&fixture).await;
    let handle = fixture
        .registry
        .get_or_spawn(SessionKey::local("plain", "interaction-rpc"));
    let (reply, receive) = tokio::sync::oneshot::channel();
    handle
        .tx
        .send(SessionCommand::Observe { reply })
        .await
        .unwrap();
    let subscription = receive.await.unwrap();
    assert!(subscription.snapshot.messages.is_empty());
    assert!(subscription.log_entries.is_none());
    assert!(subscription.session_base.is_none());
    let replay = &subscription.observer.as_ref().unwrap().replay;
    let metadata = serde_json::to_string(replay.metadata()).unwrap();
    assert!(!metadata.contains("conflict-history-body-not-retained"));
    assert!(!metadata.contains("operator note"));
    assert!(metadata.len() < marker.len());
    fixture.lease.release().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn local_interaction_conflict_reports_source_failure_instead_of_missing_recorded_answer() {
    let _guard = harnx_runtime::client::TestStateGuard::new(None).await;
    let sandbox = TestConfigSandbox::new();
    let fixture = Fixture::with_cluster(&sandbox, harnx_runtime::config::LOCAL_CLUSTER_KEY).await;
    fixture
        .log
        .append_event_async(&ag_ui_interactions::tests::ready())
        .await
        .unwrap();
    assert_eq!(
        fixture.respond("first", 3, "approve").await["result"]["outcome"],
        "applied"
    );
    fixture
        .log
        .append_event_async(&SessionLogEntry::Unknown)
        .await
        .unwrap();
    let failed = fixture.respond("first", 3, "deny").await;
    assert_eq!(failed["error"]["code"], -32003, "source failures must use the existing routing-failure error, not a shortened conflict: {failed}");
    assert!(failed["error"]["data"].is_null());
    fixture.lease.release().await.unwrap();
}

/// The worker answers the first send only after the server has sent the
/// command again. The answer is still this request's own, not a duplicate.
#[tokio::test(flavor = "multi_thread")]
async fn local_interaction_answer_is_applied_when_the_worker_is_slow_to_reply() {
    let _guard = harnx_runtime::client::TestStateGuard::new(None).await;
    let sandbox = TestConfigSandbox::new();
    let fixture = Fixture::with_cluster(&sandbox, harnx_runtime::config::LOCAL_CLUSTER_KEY).await;
    fixture
        .log
        .append_event_async(&ag_ui_interactions::tests::ready())
        .await
        .unwrap();
    for outcome in ["applied", "already_applied"] {
        fixture.answer_after_resend.store(true, Ordering::SeqCst);
        let answered = fixture.respond("first", 3, "approve").await;
        assert_eq!(answered["result"]["outcome"], outcome, "{answered}");
    }
    fixture.lease.release().await.unwrap();
}
