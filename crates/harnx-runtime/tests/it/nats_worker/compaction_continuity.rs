use super::*;
use harnx_runtime::client::{
    ChatCompletionsData, ChatCompletionsOutput, Client, ExtraConfig, Model, RequestPatches,
    SseHandler, TestStateGuard,
};
use harnx_runtime::test_utils::{MockClient, MockTurnBuilder};
use std::sync::Mutex;

struct GatedSummarizer {
    inner: MockClient,
    entered: Notify,
    release: Notify,
    calls: AtomicUsize,
}

impl GatedSummarizer {
    fn new() -> Self {
        Self {
            inner: MockClient::builder()
                .default_turn(
                    MockTurnBuilder::new()
                        .add_text_chunk("older work completed")
                        .build(),
                )
                .build(),
            entered: Notify::new(),
            release: Notify::new(),
            calls: AtomicUsize::new(0),
        }
    }
}

#[async_trait::async_trait]
impl Client for GatedSummarizer {
    fn extra_config(&self) -> Option<&ExtraConfig> {
        self.inner.extra_config()
    }
    fn patches_config(&self) -> Option<&RequestPatches> {
        self.inner.patches_config()
    }
    fn name(&self) -> &str {
        self.inner.name()
    }
    fn model(&self) -> &Model {
        self.inner.model()
    }
    fn model_mut(&mut self) -> &mut Model {
        self.inner.model_mut()
    }

    async fn chat_completions_inner(
        &self,
        client: &reqwest::Client,
        data: ChatCompletionsData,
    ) -> Result<ChatCompletionsOutput> {
        if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
            self.entered.notify_one();
            self.release.notified().await;
        }
        self.inner.chat_completions_inner(client, data).await
    }

    async fn chat_completions_streaming_inner(
        &self,
        _client: &reqwest::Client,
        _handler: &mut SseHandler,
        _data: ChatCompletionsData,
    ) -> Result<()> {
        anyhow::bail!("compaction fixture expects non-streaming requests")
    }
}

#[derive(Default)]
struct TurnRequests {
    prompts: Vec<String>,
    messages: Vec<Vec<(MessageRole, String)>>,
    replayed: Vec<harnx_core::session::Session>,
}

fn conversation_text(messages: &[harnx_core::message::Message]) -> Vec<(MessageRole, String)> {
    messages
        .iter()
        .map(|message| (message.role, message.content.to_text()))
        .filter(|(_, text)| !harnx_core::timing_identity::is_timing_notice(text))
        .collect()
}

fn capture_turns(
    requests: Arc<Mutex<TurnRequests>>,
    log: NatsSessionLog,
) -> harnx_runtime::agent_loop::AgentCallFn {
    Arc::new(move |input, config, _abort| {
        let mut input = input.clone();
        let client = MockClient::builder().build();
        let data = harnx_runtime::config::input::prepare_completion_data(
            &mut input,
            config,
            client.model(),
            false,
            &client,
        );
        let requests = requests.clone();
        let log = log.clone();
        Box::pin(async move {
            let messages = conversation_text(&data?.messages);
            // Replay the broker log before this turn writes its response or
            // starts maintenance. The worker's input restoration can otherwise
            // conceal a prompt that plain replay lost after the first turn.
            let entries = log.load_events_latest_async().await?;
            let replayed = harnx_runtime::nats_session_log::load_session_from_entries(
                &entries,
                "compaction-continuity",
            )?;
            let mut requests = requests.lock().unwrap();
            requests.prompts.push(input.raw.0.clone());
            requests.messages.push(messages);
            requests.replayed.push(replayed);
            Ok((
                format!("completed: {}", input.raw.0),
                None,
                vec![],
                CompletionTokenUsage::default(),
            ))
        })
    })
}

async fn seed_history(js: &async_nats::jetstream::Context, id: &str) -> Result<NatsSessionLog> {
    let store = SessionMetadataStore::ensure(js, 1).await?;
    store
        .create(&SessionMetadata::new(
            id,
            SessionInitializer::inline(
                "",
                Default::default(),
                SessionOverrides {
                    compress_threshold: Some(1),
                    ..Default::default()
                },
            ),
        ))
        .await?;
    let log = NatsSessionLog::new_with_replicas(js.clone(), storage_key(id), 1);
    worker::append_admitted_fixture_user(&log, "older", "older request").await?;
    log.append_event_async(&SessionLogEntry::Message {
        id: Some("old-assistant".into()),
        role: MessageRole::Assistant,
        content: harnx_core::message::MessageContent::Text("older answer".into()),
        timestamp: None,
        fence_token: None,
    })
    .await?;
    worker::append_admitted_fixture_user(&log, "remove", "remove hex").await?;
    Ok(log)
}

#[derive(Clone, Copy)]
enum QueuedWork {
    None,
    Prompt,
    ManualCompactionAndPrompt,
}

async fn run_compaction_scenario(queued: QueuedWork) -> Result<()> {
    let server = require_nats_server()
        .await?
        .expect("compaction regression requires nats-server");
    let summarizer = Arc::new(GatedSummarizer::new());
    let _state = TestStateGuard::new(Some(summarizer.clone())).await;
    let config = local_nats_runtime_config(server.url());
    config.write().stream = false;
    let requests = Arc::new(Mutex::new(TurnRequests::default()));
    let js = local_test_nats(server.url()).await?;
    let id = "compaction-continuity";
    let log = seed_history(&js, id).await?;
    let daemon = spawn_worker_daemon_with_call_fn(
        config,
        "compaction-worker",
        capture_turns(requests.clone(), log.clone()),
    )
    .await?;
    // Abort on assertion/timeout too, so a failed fixture doesn't leak a daemon.
    let _cleanup = scopeguard::guard(daemon.abort_handle(), |handle| handle.abort());
    let before = harnx_runtime::nats_metrics::snapshot().lease_acquisitions;
    activate_session(&js, id).await?;
    // The first turn's assistant is durable; its automatic summarizer has captured
    // the old prefix and retained completed turn but hasn't re-logged them yet.
    if tokio::time::timeout(CI_SAFE_TIMEOUT, summarizer.entered.notified())
        .await
        .is_err()
    {
        let entries = log.load_events_async().await?;
        anyhow::bail!("automatic summarizer wasn't called: prompts={:?}, daemon_finished={}, entries={entries:?}", requests.lock().unwrap().prompts, daemon.is_finished());
    }
    if matches!(queued, QueuedWork::ManualCompactionAndPrompt) {
        log.append_event_async(&SessionLogEntry::compact_request("manual", None))
            .await?;
    }
    let queue_new_input = !matches!(queued, QueuedWork::None);
    if queue_new_input {
        worker::append_admitted_fixture_user(&log, "export", "fix export").await?;
    }
    summarizer.release.notify_one();
    wait_for_worker_daemon_idle(&js, id, before).await?;
    let entries = log.load_events_async().await?;
    match queued {
        QueuedWork::ManualCompactionAndPrompt => {
            assert!(entries.iter().any(|(_, entry)| matches!(entry,
                SessionLogEntry::CompactResult { compaction_id, outcome: harnx_core::session::CompactOutcome::Compacted, .. }
                    if compaction_id == "manual"
            )), "manual compaction must use the new turn's durable snapshot: {entries:?}");
            let requests = requests.lock().unwrap();
            assert_eq!(requests.prompts, ["remove hex", "fix export"]);
            let replayed = &requests.replayed[1];
            assert_eq!(replayed.compaction_count, 1);
            assert_eq!(
                replayed
                    .messages
                    .iter()
                    .filter(|m| m.id.as_deref() == Some("export"))
                    .count(),
                1,
                "the queued prompt stays active after manual compaction"
            );
        }
        _ => {
            assert_scenario(&requests.lock().unwrap(), &entries, queue_new_input);
            assert_eq!(
                summarizer.calls.load(Ordering::SeqCst),
                if queue_new_input { 2 } else { 1 }
            );
        }
    }
    daemon.abort();
    let _ = daemon.await;
    Ok(())
}

fn assert_scenario(requests: &TurnRequests, entries: &[(u64, SessionLogEntry)], queued: bool) {
    let expected = if queued {
        vec!["remove hex", "fix export"]
    } else {
        vec!["remove hex"]
    };
    assert_eq!(
        requests.prompts, expected,
        "copied completed prompts must not schedule turns"
    );
    let compact_count = entries
        .iter()
        .filter(|(_, e)| matches!(e, SessionLogEntry::Compress { .. }))
        .count();
    assert_eq!(
        compact_count, 1,
        "automatic compaction only commits when its snapshot is current"
    );
    let last_prompt_id = if queued { "export" } else { "remove" };
    let completed_prompt_copies = entries
        .iter()
        .filter(|(_, e)| {
            matches!(e,
        SessionLogEntry::Message { id: Some(id), role: MessageRole::User, .. } if id == last_prompt_id)
        })
        .count();
    assert_eq!(
        completed_prompt_copies, 2,
        "successful compaction re-logs the latest completed prompt"
    );
    if queued {
        let replayed = &requests.replayed[1];
        let active = conversation_text(&replayed.messages);
        assert_eq!(
            active,
            [
                (MessageRole::User, "older request".into()),
                (MessageRole::Assistant, "older answer".into()),
                (MessageRole::User, "remove hex".into()),
                (MessageRole::Assistant, "completed: remove hex".into()),
                (MessageRole::User, "fix export".into()),
            ],
            "active history after reload"
        );
        assert_eq!(
            replayed
                .messages
                .iter()
                .filter(|message| message.id.as_deref() == Some("export"))
                .count(),
            1
        );
        assert_eq!(replayed.compaction_count, 0);
        assert_eq!(requests.messages[1], active);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn automatic_compaction_drains_without_repeating_completed_prompt() -> Result<()> {
    run_compaction_scenario(QueuedWork::None).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn automatic_compaction_runs_concurrent_new_input_once() -> Result<()> {
    run_compaction_scenario(QueuedWork::Prompt).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn manual_compaction_after_a_turn_uses_the_current_snapshot() -> Result<()> {
    run_compaction_scenario(QueuedWork::ManualCompactionAndPrompt).await
}
