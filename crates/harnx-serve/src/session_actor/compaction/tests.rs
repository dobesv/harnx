use super::*;
use crate::session_actor::tests::nats_tests::{start_serve_smoke_openai, ServeSmokeOpenAi};
use crate::test_support::{seed_nats_session, NatsSessionSeed, TestConfigSandbox};
use harnx_core::{
    message::{Message, MessageContent, MessageRole},
    session::{CompactOutcome, SessionLogEntry, UnchangedReason},
};
use harnx_runtime::{
    config::LOCAL_CLUSTER_KEY, nats_session_log::NatsSessionLog,
    nats_session_metadata::SessionMetadataStore,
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
    mock: ServeSmokeOpenAi,
    _sandbox: TestConfigSandbox,
}

impl CompactionFixture {
    async fn new() -> Self {
        let sandbox = TestConfigSandbox::new();
        let mock = start_serve_smoke_openai().await;
        sandbox.write_mock_openai_client(&mock.api_base);
        sandbox.write_agent_with_front_matter(
            "plain",
            "model: mock:test\ncompaction_agent: summarizer",
            "Compact this session.",
        );
        sandbox.write_agent_with_front_matter(
            "summarizer",
            "model: mock:test\nstream: true\ncompaction_keep_recent_turns: 0",
            "Summarize.",
        );
        let config = sandbox.config();
        let session_id = "observed-manual-compaction";
        let log = seed_completed_session(&config, session_id).await;
        let store = SessionMetadataStore::ensure(log.jetstream(), 1)
            .await
            .unwrap();
        // SessionRegistry::new has no injected call_fn.
        let registry = SessionRegistry::new(config);
        let handle = registry.get_or_spawn(SessionKey::local("plain", session_id));
        Self {
            _sandbox: sandbox,
            _registry: registry,
            handle,
            log,
            store,
            mock,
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
        assert!(observer.replay.cut().identity().log.is_some());
        assert!(subscription.log_entries.is_none());
        assert!(subscription.session_base.is_none());
        subscription
    }

    /// The compaction's outcome, once a worker has written it.
    async fn await_result(&self, compaction_id: &str) -> CompactOutcome {
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                let entries = self.log.load_events_latest_async().await.unwrap();
                let outcome = entries.into_iter().find_map(|(_, entry)| match entry {
                    SessionLogEntry::CompactResult {
                        compaction_id: id,
                        outcome,
                        ..
                    } if id == compaction_id => Some(outcome),
                    _ => None,
                });
                if let Some(outcome) = outcome {
                    return outcome;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("no worker ran the compaction")
    }

    async fn assert_admitted_request(&self, compaction_id: &str) -> Vec<(u64, SessionLogEntry)> {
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

    /// Compacting again reports the last outcome and requests nothing.
    async fn assert_nothing_to_do(&self, outcome: CompactOutcome) {
        assert_eq!(
            compact(&self.handle).await,
            CompactSubmit::NothingToDo { outcome }
        );
        let requests = self
            .log
            .load_events_latest_async()
            .await
            .unwrap()
            .into_iter()
            .filter(|(_, entry)| matches!(entry, SessionLogEntry::CompactRequest { .. }))
            .count();
        assert_eq!(requests, 1);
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
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_actor_compact_runs_an_admitted_request_on_the_local_worker() {
    harnx_core::require_nextest();
    let mut fixture = CompactionFixture::new().await;
    let _subscription = fixture.subscribe_pinned().await;
    let submitted = compact(&fixture.handle).await;
    let CompactSubmit::Submitted { compaction_id } = submitted else {
        panic!("expected submitted, got {submitted:?}");
    };
    let entries = fixture.assert_admitted_request(&compaction_id).await;

    // The worker is waiting on the summarizer's model.
    tokio::time::timeout(Duration::from_secs(60), &mut fixture.mock.first_request)
        .await
        .expect("no worker ran the compaction")
        .unwrap();
    assert_eq!(
        compact(&fixture.handle).await,
        CompactSubmit::AlreadyInFlight {
            compaction_id: compaction_id.clone()
        }
    );
    assert_eq!(
        fixture.log.load_events_latest_async().await.unwrap(),
        entries
    );
    fixture.assert_admission_head(&compaction_id).await;

    let _ = std::mem::replace(&mut fixture.mock.release_first, oneshot::channel().0).send(());
    let outcome = fixture.await_result(&compaction_id).await;
    assert_eq!(outcome, CompactOutcome::Compacted);
    fixture
        .assert_nothing_to_do(CompactOutcome::Compacted)
        .await;
    let unchanged = CompactOutcome::Unchanged(UnchangedReason::NothingEligible);
    fixture
        .log
        .append_event_async(&SessionLogEntry::compact_result(
            &compaction_id,
            unchanged.clone(),
        ))
        .await
        .unwrap();
    fixture.assert_nothing_to_do(unchanged).await;
    fixture
        .handle
        .tx
        .send(SessionCommand::Unsubscribe)
        .await
        .unwrap();
    fixture.mock.task.abort();
}
