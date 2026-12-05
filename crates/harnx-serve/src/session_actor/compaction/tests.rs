use super::*;
use crate::test_support::{seed_nats_session, NatsSessionSeed, TestConfigSandbox};
use futures_util::{FutureExt, StreamExt};
use harnx_core::{
    message::{Message, MessageContent, MessageRole},
    session::{CompactOutcome, SessionLogEntry, UnchangedReason},
};
use harnx_runtime::{
    config::LOCAL_CLUSTER_KEY,
    nats_session_log::NatsSessionLog,
    nats_session_metadata::SessionMetadataStore,
    nats_worker::{control_subject, notify_subject, ControlCommand, SessionActivate},
};
use tokio::sync::oneshot;

async fn compact(handle: &SessionHandle) -> CompactSubmit {
    let (reply, result) = oneshot::channel();
    handle
        .tx
        .send(SessionCommand::Compact { reply })
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(30), result)
        .await
        .unwrap()
        .unwrap()
        .expect("production actor compact")
}

async fn seed_completed_session(config: &Config, session_id: &str) -> NatsSessionLog {
    assert!(
        seed_nats_session(
            config,
            NatsSessionSeed {
                agent: "plain",
                session_id,
                messages: &[
                    Message::new(
                        MessageRole::User,
                        MessageContent::Text("remember this".into())
                    ),
                    Message::new(
                        MessageRole::Assistant,
                        MessageContent::Text("remembered".into())
                    ),
                ],
            }
        )
        .await,
        "real NATS required"
    );
    let js = config.nats_jetstream(LOCAL_CLUSTER_KEY).await.unwrap();
    let storage = harnx_core::session_identity::session_key(Some("plain"), session_id);
    let log = NatsSessionLog::new(js, storage).with_replicas(1);
    log.append_event_async(&SessionLogEntry::TurnEnd {
        through_seq: 1,
        fence_token: 1,
        timestamp: None,
        usage: None,
        context_tokens: None,
    })
    .await
    .unwrap();
    log
}

struct CompactionFixture {
    _registry: SessionRegistry,
    handle: SessionHandle,
    log: NatsSessionLog,
    store: SessionMetadataStore,
    tap_context: async_nats::jetstream::Context,
    controls: async_nats::Subscriber,
    activations: async_nats::Subscriber,
    _sandbox: TestConfigSandbox,
}

impl CompactionFixture {
    async fn new() -> Self {
        let sandbox = TestConfigSandbox::new();
        sandbox.write_agent("plain", "Compact this session.");
        let config = sandbox.config();
        let session_id = "observed-manual-compaction";
        let log = seed_completed_session(&config, session_id).await;
        let store = SessionMetadataStore::ensure(log.jetstream(), 1)
            .await
            .unwrap();
        let client = config.nats_client(LOCAL_CLUSTER_KEY).await.unwrap();
        let tap_context = async_nats::jetstream::new(client.clone());
        let controls = client
            .subscribe(control_subject(log.storage_key()))
            .await
            .unwrap();
        let activations = client
            .subscribe(notify_subject(LOCAL_CLUSTER_KEY))
            .await
            .unwrap();
        tap_context.query_account().await.unwrap();
        // SessionRegistry::new has no injected call_fn.
        let registry = SessionRegistry::new(config);
        let handle = registry.get_or_spawn(SessionKey::local("plain", session_id));
        Self {
            _sandbox: sandbox,
            _registry: registry,
            handle,
            log,
            store,
            tap_context,
            controls,
            activations,
        }
    }

    async fn subscribe_pinned(&self) -> SubscribeResult {
        // Subscribe first so Compact uses the actor's existing observer pin
        // rather than a materialized compatibility read.
        let (reply, result) = oneshot::channel();
        self.handle
            .tx
            .send(SessionCommand::Subscribe { reply })
            .await
            .unwrap();
        let subscription = result.await.unwrap();
        assert!(subscription.observer_error.is_none());
        let observer = subscription.observer.as_ref().expect("actor observer");
        assert_eq!(observer.replay.cut().upper_sequence(), 3);
        assert!(observer.replay.cut().identity().stream_created_at.is_some());
        assert!(subscription.log_entries.is_none());
        assert!(subscription.session_base.is_none());
        subscription
    }

    async fn assert_submitted_request(&self, compaction_id: &str) -> Vec<(u64, SessionLogEntry)> {
        let entries = self.log.load_events_latest_async().await.unwrap();
        assert_eq!(entries.len(), 4);
        assert!(
            matches!(&entries[3].1, SessionLogEntry::CompactRequest { compaction_id: id, requested_by, .. }
            if id == compaction_id && requested_by.as_deref() == Some("web"))
        );
        let bound = self
            .store
            .prompt_admission(self.log.storage_key(), compaction_id)
            .await
            .unwrap()
            .expect("manual compaction admission binding");
        assert_eq!(bound.invocation_id.as_str(), compaction_id);
        assert_eq!(bound.prompt_content, None);
        self.assert_admission_head(compaction_id).await;
        entries
    }

    async fn assert_admission_head(&self, compaction_id: &str) {
        assert_eq!(
            self.store
                .admission_head(self.log.storage_key())
                .await
                .unwrap()
                .as_deref(),
            Some(compaction_id)
        );
    }

    async fn assert_worker_announcements(&mut self, compaction_id: &str) {
        let hint = tokio::time::timeout(Duration::from_secs(30), self.controls.next())
            .await
            .unwrap()
            .expect("live worker hint");
        assert!(
            matches!(serde_json::from_slice::<ControlCommand>(&hint.payload).unwrap(),
            ControlCommand::Compact { compaction_id: id } if id == compaction_id)
        );
        let activation = tokio::time::timeout(Duration::from_secs(30), self.activations.next())
            .await
            .unwrap()
            .expect("worker activation");
        let activation: SessionActivate = serde_json::from_slice(&activation.payload).unwrap();
        assert_eq!(activation.session_id, self.log.storage_key());
        assert_eq!(activation.requested_seq, Some(4));
        assert_eq!(activation.target_worker_id, None);
    }

    async fn assert_skipped_requests(
        &self,
        compaction_id: &str,
        entries: Vec<(u64, SessionLogEntry)>,
    ) {
        assert_eq!(
            compact(&self.handle).await,
            CompactSubmit::AlreadyInFlight {
                compaction_id: compaction_id.to_owned()
            }
        );
        assert_eq!(self.log.load_events_latest_async().await.unwrap(), entries);
        for outcome in [
            CompactOutcome::Compacted,
            CompactOutcome::Unchanged(UnchangedReason::NothingEligible),
        ] {
            self.log
                .append_event_async(&SessionLogEntry::compact_result(
                    compaction_id,
                    outcome.clone(),
                ))
                .await
                .unwrap();
            let before = self.log.load_events_latest_async().await.unwrap();
            assert_eq!(
                compact(&self.handle).await,
                CompactSubmit::NothingToDo { outcome }
            );
            assert_eq!(self.log.load_events_latest_async().await.unwrap(), before);
        }
    }

    async fn assert_no_further_announcements(&mut self) {
        self.tap_context.query_account().await.unwrap();
        assert!(
            self.controls.next().now_or_never().is_none(),
            "skips must not send worker hints"
        );
        assert!(
            self.activations.next().now_or_never().is_none(),
            "skips must not activate workers"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_actor_compact_submits_observed_request_with_admission_and_worker_announcements() {
    harnx_core::require_nextest();
    let mut fixture = CompactionFixture::new().await;
    let _subscription = fixture.subscribe_pinned().await;
    let submitted = compact(&fixture.handle).await;
    let CompactSubmit::Submitted { compaction_id } = submitted else {
        panic!("expected submitted, got {submitted:?}");
    };
    let entries = fixture.assert_submitted_request(&compaction_id).await;
    fixture.assert_worker_announcements(&compaction_id).await;
    fixture
        .assert_skipped_requests(&compaction_id, entries)
        .await;
    fixture.assert_admission_head(&compaction_id).await;
    fixture.assert_no_further_announcements().await;
    fixture
        .handle
        .tx
        .send(SessionCommand::Unsubscribe)
        .await
        .unwrap();
}
