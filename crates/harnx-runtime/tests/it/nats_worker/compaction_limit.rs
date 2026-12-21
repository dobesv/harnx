//! Broker-backed tests for `max_compactions_without_input` (#319): a worker
//! turn that keeps compacting without new outside input stops before its
//! next model call, and new input (a follow-up prompt or steering folded
//! into the running turn) starts the count again.
//!
//! The model fixture controls when the next round compacts through the usage
//! it reports: a response with a large `input_tokens` pushes the session over
//! its `compress_threshold`, so the next round's preflight compacts; a
//! compaction resets the measured context, so later rounds stay below it
//! until the model reports a large size again.

use super::*;
use harnx_runtime::client::{
    ChatCompletionsData, ChatCompletionsOutput, Client, ExtraConfig, Model, RequestPatches,
    SseHandler, TestStateGuard,
};
use harnx_runtime::test_utils::{MockClient, MockTurnBuilder};
use std::sync::Mutex;
use tokio::sync::Notify;

const THRESHOLD: usize = 50_000;
const SUMMARY: &str = "older work completed";
const SUMMARY_NOTE: &str = "[Runtime note] Earlier conversation summary";

/// The summarizer used by every compaction. `gate` names the zero-based call
/// that waits for the test to release it; the others answer at once.
struct Summarizer {
    inner: MockClient,
    gate: AtomicUsize,
    entered: Notify,
    release: Notify,
    calls: AtomicUsize,
}

impl Summarizer {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: MockClient::builder()
                .default_turn(MockTurnBuilder::new().add_text_chunk(SUMMARY).build())
                .build(),
            gate: AtomicUsize::new(usize::MAX),
            entered: Notify::new(),
            release: Notify::new(),
            calls: AtomicUsize::new(0),
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl Client for Summarizer {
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
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        if call == self.gate.load(Ordering::SeqCst) {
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
        anyhow::bail!("compaction-limit fixture expects non-streaming requests")
    }
}

/// What the model does on one call.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Reply {
    /// Call a tool; `compact_next` reports a context over the threshold.
    Tool { compact_next: bool },
    /// Answer and end the turn.
    Done,
}

type Request = Vec<(MessageRole, String)>;
type Step = Box<dyn Fn(usize, &Request) -> Reply + Send + Sync>;

/// A scripted model: `step(call_index, request)` picks each reply. The call
/// numbered `gate` waits after recording its request until the test releases
/// it.
// qual:allow(srp, god_struct) reason: "test double: the request log and the call gate are read by the same model closure in call_fn"
struct ScriptedModel {
    requests: Mutex<Vec<Request>>,
    step: Step,
    gate: AtomicUsize,
    entered: Notify,
    release: Notify,
}

impl ScriptedModel {
    fn new(step: impl Fn(usize, &Request) -> Reply + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            requests: Mutex::new(Vec::new()),
            step: Box::new(step),
            gate: AtomicUsize::new(usize::MAX),
            entered: Notify::new(),
            release: Notify::new(),
        })
    }

    fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }

    fn calls(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    fn call_fn(self: &Arc<Self>) -> harnx_runtime::agent_loop::AgentCallFn {
        let model = Arc::clone(self);
        Arc::new(move |input, config, _abort| {
            let model = Arc::clone(&model);
            let messages = harnx_runtime::config::input::build_messages(input, config).map(|m| {
                m.into_iter()
                    .map(|m| (m.role, m.content.to_text()))
                    .collect::<Request>()
            });
            Box::pin(async move {
                let messages = messages?;
                let call = {
                    let mut requests = model.requests.lock().unwrap();
                    requests.push(messages.clone());
                    requests.len() - 1
                };
                if call == model.gate.load(Ordering::SeqCst) {
                    model.entered.notify_one();
                    model.release.notified().await;
                }
                Ok(match (model.step)(call, &messages) {
                    Reply::Tool { compact_next } => (
                        format!("round-{call}"),
                        None,
                        vec![ToolCall::new(
                            "echo".to_string(),
                            json!({}),
                            Some(format!("call-{call}")),
                            None,
                        )],
                        CompletionTokenUsage::new(
                            Some(if compact_next {
                                2 * THRESHOLD as u64
                            } else {
                                1
                            }),
                            Some(1),
                            None,
                        ),
                    ),
                    Reply::Done => (
                        format!("done-{call}"),
                        None,
                        vec![],
                        CompletionTokenUsage::new(Some(1), Some(1), None),
                    ),
                })
            })
        })
    }
}

fn mentions(request: &Request, needle: &str) -> bool {
    request.iter().any(|(_, text)| text.contains(needle))
}

struct Fixture {
    _server: crate::common::NatsServerHandle,
    _state: TestStateGuard<'static>,
    summarizer: Arc<Summarizer>,
    model: Arc<ScriptedModel>,
    daemon: tokio::task::JoinHandle<Result<()>>,
    js: async_nats::jetstream::Context,
    log: NatsSessionLog,
    id: String,
}

impl Fixture {
    /// `None` when nats-server isn't available; the test then skips, as the
    /// other broker tests do (`require_nats_server`).
    async fn start(id: &str, limit: usize, model: Arc<ScriptedModel>) -> Result<Option<Self>> {
        Self::start_with(id, limit, model, |_| {}).await
    }

    async fn start_with(
        id: &str,
        limit: usize,
        model: Arc<ScriptedModel>,
        configure: impl FnOnce(&mut harnx_runtime::config::Config),
    ) -> Result<Option<Self>> {
        let Some(server) = require_nats_server().await? else {
            return Ok(None);
        };
        let summarizer = Summarizer::new();
        let state = TestStateGuard::new(Some(summarizer.clone())).await;
        let config = local_nats_runtime_config(server.url());
        {
            let mut config = config.write();
            config.stream = false;
            config.max_compactions_without_input = limit;
            configure(&mut config);
        }
        let daemon =
            spawn_worker_daemon_with_call_fn(config, &format!("{id}-worker"), model.call_fn())
                .await?;
        let js = local_test_nats(server.url()).await?;
        SessionMetadataStore::ensure(&js, 1)
            .await?
            .create(&SessionMetadata::new(
                id,
                SessionInitializer::inline(
                    "",
                    Default::default(),
                    SessionOverrides {
                        compress_threshold: Some(THRESHOLD),
                        ..Default::default()
                    },
                ),
            ))
            .await?;
        let log = NatsSessionLog::new_with_replicas(js.clone(), storage_key(id), 1);
        Ok(Some(Self {
            _server: server,
            _state: state,
            summarizer,
            model,
            daemon,
            js,
            log,
            id: id.into(),
        }))
    }

    async fn prompt(&self, id: &str, text: &str) -> Result<()> {
        worker::append_admitted_fixture_user(&self.log, id, text).await?;
        Ok(())
    }

    /// Append a prompt, activate the session and wait until the worker lets
    /// it go.
    async fn run_turn(&self, id: &str, text: &str) -> Result<()> {
        let before = harnx_runtime::nats_metrics::snapshot().lease_acquisitions;
        self.prompt(id, text).await?;
        activate_session(&self.js, &self.id).await?;
        self.wait_idle(before).await
    }

    async fn wait_idle(&self, before: u64) -> Result<()> {
        wait_for_worker_daemon_idle(&self.js, &self.id, before).await
    }

    async fn entries(&self) -> Result<Vec<(u64, SessionLogEntry)>> {
        self.log.load_events_async().await
    }

    /// Compaction-limit stops recorded in the log, as (limit, compactions).
    async fn stops(&self) -> Result<Vec<(u64, u64)>> {
        Ok(self
            .entries()
            .await?
            .into_iter()
            .filter_map(|(_, entry)| match entry {
                SessionLogEntry::Error { message, .. } => {
                    harnx_runtime::terminated_result::parse_compaction_limit_terminal(&message)
                        .map(|stop| (stop.limit, stop.compactions))
                }
                _ => None,
            })
            .collect())
    }

    /// The count a worker resuming this session would start from.
    async fn replayed_count(&self) -> Result<u64> {
        replay_count(&self.entries().await?, &self.id)
    }

    async fn describe(&self) -> String {
        format!(
            "model calls={}, summarizer calls={}, entries={:#?}",
            self.model.calls(),
            self.summarizer.calls(),
            self.entries().await.ok()
        )
    }
}

/// The count replay rebuilds from `entries`.
fn replay_count(entries: &[(u64, SessionLogEntry)], id: &str) -> Result<u64> {
    let entries = entries
        .iter()
        .map(|(seq, entry)| (*seq as usize, entry.clone()))
        .collect::<Vec<_>>();
    let session = harnx_runtime::config::session::replay_nats_entries_into_session(
        &entries,
        id,
        Default::default(),
        false,
    )?;
    Ok(session.compactions_since_prompt)
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.daemon.abort();
    }
}

/// (i) A turn that hits the limit records a real stop; a follow-up prompt on
/// the same session runs a new turn whose first request reaches the model
/// with the saved summary in context.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn follow_up_after_a_recorded_stop_reaches_the_model_with_the_summary() -> Result<()> {
    let model = ScriptedModel::new(|_, request| {
        if mentions(request, "follow up") {
            Reply::Done
        } else {
            Reply::Tool { compact_next: true }
        }
    });
    let Some(fx) = Fixture::start("limit-follow-up", 1, model).await? else {
        return Ok(());
    };

    fx.run_turn("p1", "loop forever").await?;
    assert_eq!(fx.stops().await?, [(1, 1)], "{}", fx.describe().await);
    assert_eq!(fx.model.calls(), 1, "{}", fx.describe().await);
    assert_eq!(fx.summarizer.calls(), 1);
    assert_eq!(fx.replayed_count().await?, 1);

    fx.run_turn("p2", "follow up").await?;
    let requests = fx.model.requests();
    assert_eq!(requests.len(), 2, "{}", fx.describe().await);
    assert!(mentions(&requests[1], SUMMARY_NOTE), "{:?}", requests[1]);
    assert!(mentions(&requests[1], SUMMARY), "{:?}", requests[1]);
    assert!(mentions(&requests[1], "follow up"), "{:?}", requests[1]);
    assert_eq!(fx.stops().await?.len(), 1);
    assert_eq!(fx.replayed_count().await?, 0);
    Ok(())
}

/// (l) Steering admitted while a tool round runs is folded into the next
/// round with its durable id, which resets the count. At limit 2, with one
/// compaction before the fold, the turn needs two more compactions to stop:
/// the first one after the fold counts 1, live and on reload.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steering_folded_mid_turn_resets_and_the_next_compaction_counts_one() -> Result<()> {
    let model = ScriptedModel::new(|call, _| match call {
        1 => Reply::Tool {
            compact_next: false,
        },
        _ => Reply::Tool { compact_next: true },
    });
    model.gate.store(1, Ordering::SeqCst);
    let Some(fx) = Fixture::start("limit-steering", 2, model).await? else {
        return Ok(());
    };
    let before = harnx_runtime::nats_metrics::snapshot().lease_acquisitions;
    let entered = fx.model.entered.notified();
    fx.prompt("p1", "start").await?;
    activate_session(&fx.js, &fx.id).await?;
    tokio::time::timeout(CI_SAFE_TIMEOUT, entered).await?;
    fx.prompt("steer-1", "steer now").await?;
    fx.model.release.notify_one();
    fx.wait_idle(before).await?;

    let requests = fx.model.requests();
    assert!(!mentions(&requests[1], "steer now"));
    assert!(mentions(&requests[2], "steer now"), "{:?}", requests[2]);
    // Calls: 0, compaction, 1 (steering admitted), 2 (fold), compaction
    // (count 1), 3, compaction (count 2), stop. Without the reset the
    // compaction after the fold would have reached 2 and stopped before 3.
    assert_eq!(requests.len(), 4, "{}", fx.describe().await);
    assert_eq!(fx.summarizer.calls(), 3, "{}", fx.describe().await);
    assert_eq!(fx.stops().await?, [(2, 2)], "{}", fx.describe().await);
    let entries = fx.entries().await?;
    let last_compress = entries
        .iter()
        .rposition(|(_, entry)| matches!(entry, SessionLogEntry::Compress { .. }))
        .unwrap();
    assert_eq!(replay_count(&entries[..last_compress], &fx.id)?, 1);
    assert_eq!(fx.replayed_count().await?, 2);
    Ok(())
}

/// How the turn continues after the call the unfolded-prompt peek allowed.
#[derive(Clone, Copy, PartialEq, Debug)]
enum AfterPeek {
    /// The next round folds the steering without compacting.
    Fold,
    /// The fold round also compacts.
    FoldAndCompact,
    /// The allowed call answers, ending the turn; the steering becomes the
    /// next turn's prompt.
    FinalAnswer,
}

/// (o) At limit 1, steering lands while round 2's preflight summarizer runs,
/// so the log reads prompt then `Compress`. The post-compaction check sees
/// the unfolded prompt and lets the model call through (the steering isn't
/// in that request yet); the next round folds it.
async fn steering_during_compaction(id: &str, after: AfterPeek) -> Result<Option<Fixture>> {
    let model = ScriptedModel::new(move |call, _| match (call, after) {
        (0, _) => Reply::Tool { compact_next: true },
        (1, AfterPeek::Fold) => Reply::Tool {
            compact_next: false,
        },
        (1, AfterPeek::FoldAndCompact) => Reply::Tool { compact_next: true },
        (1, AfterPeek::FinalAnswer) => Reply::Done,
        (_, AfterPeek::FinalAnswer) => Reply::Done,
        _ => Reply::Tool { compact_next: true },
    });
    // Hold the fold round's request so the test can read the log as it
    // stands then.
    model.gate.store(2, Ordering::SeqCst);
    let Some(fx) = Fixture::start(id, 1, model).await? else {
        return Ok(None);
    };
    fx.summarizer.gate.store(0, Ordering::SeqCst);
    let before = harnx_runtime::nats_metrics::snapshot().lease_acquisitions;
    let summarizing = fx.summarizer.entered.notified();
    fx.prompt("p1", "start").await?;
    activate_session(&fx.js, &fx.id).await?;
    tokio::time::timeout(CI_SAFE_TIMEOUT, summarizing).await?;
    let folding = fx.model.entered.notified();
    fx.prompt("steer-1", "steer now").await?;
    fx.summarizer.release.notify_one();
    tokio::time::timeout(CI_SAFE_TIMEOUT, folding).await?;

    let requests = fx.model.requests();
    assert_eq!(requests.len(), 3, "{}", fx.describe().await);
    assert!(
        !mentions(&requests[1], "steer now"),
        "the peek-allowed call precedes the fold"
    );
    assert!(mentions(&requests[2], "steer now"), "{:?}", requests[2]);
    let order = fx
        .entries()
        .await?
        .into_iter()
        .filter_map(|(_, entry)| match entry {
            SessionLogEntry::Message {
                id: Some(id),
                role: MessageRole::User,
                ..
            } if id == "steer-1" => Some("steer"),
            SessionLogEntry::Compress { .. } => Some("compress"),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(order[..2], ["steer", "compress"], "{}", fx.describe().await);
    fx.model.release.notify_one();
    fx.wait_idle(before).await?;
    Ok(Some(fx))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn steering_during_compaction_defers_the_stop_and_resets_live() -> Result<()> {
    let Some(fx) = steering_during_compaction("limit-peek-fold", AfterPeek::Fold).await? else {
        return Ok(());
    };
    // Live count 0 after the fold: round 4 passes its first check, compacts
    // (the second summarizer call) and only then stops. A live count of 1
    // would have stopped before that summarizer call.
    assert_eq!(fx.summarizer.calls(), 2, "{}", fx.describe().await);
    assert_eq!(fx.model.calls(), 3);
    assert_eq!(fx.stops().await?, [(1, 1)], "{}", fx.describe().await);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn steering_folded_in_a_compacting_round_reaches_the_model_then_stops() -> Result<()> {
    let Some(fx) =
        steering_during_compaction("limit-peek-coincide", AfterPeek::FoldAndCompact).await?
    else {
        return Ok(());
    };
    // The fold round compacted (count 1) but still reached the model; the
    // following round stops before any further summarizer call.
    assert_eq!(fx.summarizer.calls(), 2, "{}", fx.describe().await);
    assert_eq!(fx.model.calls(), 3);
    assert_eq!(fx.stops().await?, [(1, 1)], "{}", fx.describe().await);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn steering_queued_behind_a_final_answer_runs_as_the_next_turn() -> Result<()> {
    let Some(fx) = steering_during_compaction("limit-peek-final", AfterPeek::FinalAnswer).await?
    else {
        return Ok(());
    };
    assert_eq!(fx.model.calls(), 3, "{}", fx.describe().await);
    assert_eq!(fx.summarizer.calls(), 1);
    assert!(fx.stops().await?.is_empty(), "{}", fx.describe().await);
    // Replay counts the compaction logged after the steering prompt.
    assert_eq!(fx.replayed_count().await?, 1);
    Ok(())
}

/// (o, no steering) Without pending input the post-compaction check stops
/// the turn before its next model call.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn compaction_without_steering_stops_before_the_next_model_call() -> Result<()> {
    let model = ScriptedModel::new(|_, _| Reply::Tool { compact_next: true });
    let Some(fx) = Fixture::start("limit-no-steering", 1, model).await? else {
        return Ok(());
    };
    fx.run_turn("p1", "start").await?;
    assert_eq!(fx.model.calls(), 1, "{}", fx.describe().await);
    assert_eq!(fx.summarizer.calls(), 1);
    assert_eq!(fx.stops().await?, [(1, 1)], "{}", fx.describe().await);
    Ok(())
}

/// Leaves the log as a worker that crashed mid-turn would: `rows` appended
/// under a dead worker's lease after the admitted prompt.
async fn crashed_turn(fx: &Fixture, rows: Vec<SessionLogEntry>) -> Result<()> {
    crashed_turn_with_queued_prompt(fx, rows, None, Vec::new()).await
}

/// Like [`crashed_turn`], with an optional client prompt `(id, text)`
/// admitted between `before` and `after`, while the dead worker held the
/// lease.
async fn crashed_turn_with_queued_prompt(
    fx: &Fixture,
    before: Vec<SessionLogEntry>,
    queued: Option<(&str, &str)>,
    after: Vec<SessionLogEntry>,
) -> Result<()> {
    fx.prompt("p1", "start").await?;
    let lease = acquire_test_lease(fx.js.clone(), &fx.id, "crashed-worker").await?;
    let backend = generation::fenced_backend(&fx.js, &storage_key(&fx.id)).await?;
    for row in before {
        backend.append_event(&row).await?;
    }
    if let Some((id, text)) = queued {
        fx.prompt(id, text).await?;
    }
    for row in after {
        backend.append_event(&row).await?;
    }
    lease.release().await?;
    Ok(())
}

fn compress() -> SessionLogEntry {
    SessionLogEntry::Compress {
        prompt: SUMMARY.into(),
    }
}

fn prompt_copy() -> SessionLogEntry {
    SessionLogEntry::Message {
        id: Some("p1".into()),
        role: MessageRole::User,
        content: harnx_core::message::MessageContent::Text("start".into()),
        timestamp: None,
        fence_token: None,
    }
}

/// (o, crash re-run) A turn that crashed after a tool round and a compaction
/// that reached the limit is re-run without a fresh allowance: it stops
/// before any summarizer or model call.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn crash_rerun_at_the_limit_stops_without_summarizer_or_model_call() -> Result<()> {
    let model = ScriptedModel::new(|_, _| Reply::Tool { compact_next: true });
    let Some(fx) = Fixture::start("limit-crash-rerun", 1, model).await? else {
        return Ok(());
    };
    crashed_turn(
        &fx,
        vec![
            SessionLogEntry::ToolCalls {
                text: "round-0".into(),
                thought: None,
                calls: vec![ToolCall::new(
                    "echo".into(),
                    json!({}),
                    Some("call-0".into()),
                    None,
                )],
                timestamp: None,
                fence_token: None,
            },
            SessionLogEntry::ToolResults {
                handoff_selection: None,
                results: vec![harnx_core::session::ToolOutput {
                    user_surfaces: Vec::new(),
                    id: Some("call-0".into()),
                    name: "echo".into(),
                    output: json!({"ok": true}),
                    markdown: None,
                    content: Vec::new(),
                    switch_agent: None,
                    coalesce_key: None,
                }],
                timestamp: None,
            },
            compress(),
            prompt_copy(),
        ],
    )
    .await?;
    assert_eq!(fx.replayed_count().await?, 1);
    let before = harnx_runtime::nats_metrics::snapshot().lease_acquisitions;
    activate_session(&fx.js, &fx.id).await?;
    fx.wait_idle(before).await?;

    assert_eq!(fx.model.calls(), 0, "{}", fx.describe().await);
    assert_eq!(fx.summarizer.calls(), 0);
    assert_eq!(fx.stops().await?, [(1, 1)], "{}", fx.describe().await);
    assert_eq!(fx.replayed_count().await?, 1);
    Ok(())
}

/// A crashed tool round re-runs without a fresh allowance, but a prompt
/// queued behind the orphan round is new input: the re-run is a delivery
/// round, so it reaches the model even though replay restores the count at
/// the limit.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn crash_rerun_with_a_queued_prompt_at_the_limit_reaches_the_model() -> Result<()> {
    let model = ScriptedModel::new(|_, _| Reply::Done);
    let Some(fx) = Fixture::start("limit-crash-queued", 1, model).await? else {
        return Ok(());
    };
    crashed_turn_with_queued_prompt(
        &fx,
        vec![
            SessionLogEntry::ToolCalls {
                text: "round-0".into(),
                thought: None,
                calls: vec![ToolCall::new(
                    "echo".into(),
                    json!({}),
                    Some("call-0".into()),
                    None,
                )],
                timestamp: None,
                fence_token: None,
            },
            SessionLogEntry::ToolResults {
                handoff_selection: None,
                results: vec![harnx_core::session::ToolOutput {
                    user_surfaces: Vec::new(),
                    id: Some("call-0".into()),
                    name: "echo".into(),
                    output: json!({"ok": true}),
                    markdown: None,
                    content: Vec::new(),
                    switch_agent: None,
                    coalesce_key: None,
                }],
                timestamp: None,
            },
        ],
        Some(("p2", "queued question")),
        // The compaction keeps the queued prompt too, under its original id.
        vec![
            compress(),
            prompt_copy(),
            SessionLogEntry::Message {
                id: Some("p2".into()),
                role: MessageRole::User,
                content: harnx_core::message::MessageContent::Text("queued question".into()),
                timestamp: None,
                fence_token: None,
            },
        ],
    )
    .await?;
    assert_eq!(fx.replayed_count().await?, 1);
    let before = harnx_runtime::nats_metrics::snapshot().lease_acquisitions;
    activate_session(&fx.js, &fx.id).await?;
    fx.wait_idle(before).await?;

    assert_eq!(fx.model.calls(), 1, "{}", fx.describe().await);
    assert!(
        mentions(&fx.model.requests()[0], "queued question"),
        "{}",
        fx.describe().await
    );
    assert_eq!(fx.summarizer.calls(), 0);
    assert_eq!(fx.stops().await?, [], "{}", fx.describe().await);
    Ok(())
}

/// Accepted recovery edge (plan Decisions item 3): a crash after the
/// compaction marker but before any response leaves the admission looking
/// idle, so the re-run gets one exempt delivery round. The count isn't
/// reset, so the next round stops.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn crash_before_any_response_grants_at_most_one_exempt_round() -> Result<()> {
    let model = ScriptedModel::new(|_, _| Reply::Tool {
        compact_next: false,
    });
    let Some(fx) = Fixture::start("limit-crash-idle", 1, model).await? else {
        return Ok(());
    };
    crashed_turn(&fx, vec![compress(), prompt_copy()]).await?;
    assert_eq!(fx.replayed_count().await?, 1);
    let before = harnx_runtime::nats_metrics::snapshot().lease_acquisitions;
    activate_session(&fx.js, &fx.id).await?;
    fx.wait_idle(before).await?;

    assert!(fx.model.calls() <= 1, "{}", fx.describe().await);
    assert_eq!(fx.summarizer.calls(), 0);
    assert_eq!(fx.stops().await?, [(1, 1)], "{}", fx.describe().await);
    assert_eq!(fx.replayed_count().await?, 1, "the count is unchanged");
    Ok(())
}

/// A Stop-hook resume logs its own user row under the worker's fence. That
/// row continues the turn, so the post-compaction probe must not count it as
/// input waiting behind the turn: a compaction that reaches the limit in the
/// resumed round stops before the next model call. Call 0 answers, the hook
/// resumes, call 1 runs a tool and reports a large context, and the next
/// round's compaction reaches the limit.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_hook_resume_round_that_reaches_the_limit_stops() -> Result<()> {
    let model = ScriptedModel::new(|call, _| match call {
        0 => Reply::Done,
        _ => Reply::Tool { compact_next: true },
    });
    let Some(fx) = Fixture::start_with("limit-stop-hook-resume", 1, model, |config| {
        config.data.hooks = Some(Box::new(harnx_core::hooks::HooksConfig {
            stop: harnx_core::hooks::EventHooksList {
                entries: vec![harnx_core::hooks::EventHookEntry::Full(
                    harnx_core::hooks::EventHookDefinition {
                        name: "keep-going".into(),
                        source: harnx_core::middleware::MiddlewareSourceConfig::Bash {
                            bash: "resume \"keep going\"".into(),
                        },
                        tools: vec![],
                        fetch: vec![],
                        timeout: std::time::Duration::from_secs(30),
                        on_error: harnx_core::hooks::EventHookOnError::Allow,
                    },
                )],
            },
            max_resume: Some(3),
            ..Default::default()
        }));
    })
    .await?
    else {
        return Ok(());
    };

    fx.run_turn("p1", "start").await?;
    assert_eq!(fx.summarizer.calls(), 1, "{}", fx.describe().await);
    assert_eq!(fx.model.calls(), 2, "{}", fx.describe().await);
    assert_eq!(fx.stops().await?, [(1, 1)], "{}", fx.describe().await);
    let resume_rows = fx
        .entries()
        .await?
        .into_iter()
        .filter_map(|(_, entry)| match entry {
            SessionLogEntry::Message {
                id: Some(id),
                fence_token: Some(_),
                ..
            } if harnx_core::runtime_note::is_turn_resume_message_id(&id) => Some(id),
            _ => None,
        })
        // Compaction re-logs the kept suffix, so count identities, not rows.
        .collect::<std::collections::HashSet<_>>();
    assert_eq!(resume_rows.len(), 1, "{}", fx.describe().await);
    assert_eq!(fx.replayed_count().await?, 1);
    Ok(())
}
