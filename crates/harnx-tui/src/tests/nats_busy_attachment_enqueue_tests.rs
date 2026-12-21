//! A follow-up with an attachment, sent while a turn is busy, reaches the
//! running worker the same way plain text does: it is appended to the durable
//! session at once, wakes a wait that stops on new messages, and the model's
//! next request carries the attachment body (#3523).
//!
//! Real broker, worker and wait tool; only the model is stubbed. The cluster
//! is a configured non-local one so the test-only local-cluster bypass in
//! `enqueue_pending_into_active_turn` does not apply.
use crate::interaction_confirmation::live_harness::{
    attached_tui, restore_broker_env, set_broker_env, start_toolset,
};
use crate::test_utils::{TestEnvironment, ENV_LOCK};
use crate::types::{TranscriptItem, Tui};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use harnx_core::{
    instance::ServerScope, message::MessageRole, session::SessionLogEntry, tool::ToolCall,
};
use harnx_runtime::{
    agent_loop::AgentCallFn,
    config::{Config, ConfigLock, GlobalConfig},
    nats_local_server::SharedNatsServer,
    nats_session_log::NatsSessionLog,
    nats_worker::{run_worker_daemon, WorkerDaemonConfig},
    NatsSession,
};
use harnx_toolset::{CancellationGuarantee, ToolInvocation, ToolInvokeError, ToolSpec, Toolset};
use serde_json::{json, Value};
use std::{ffi::OsString, path::Path, sync::Arc, time::Duration};
use tokio::sync::mpsc;
use tokio_util::{sync::CancellationToken, task::AbortOnDropHandle};

const CLUSTER: &str = "busy-attachment-test";
const AGENT: &str = "busy-attachment-agent";
const SESSION: &str = "busy-attachment-session";
/// Setup and delivery bound; well short of `WAIT_LIMIT`.
const WAIT: Duration = Duration::from_secs(20);
/// The wait tool's own limit. Reaching it means the message never woke it.
const WAIT_LIMIT: Duration = Duration::from_secs(60);
const START: &str = "start waiting for a follow-up";
const CAPTION: &str = "caption sent with the paste";
const MARKER: &str = "busy-paste-body-3523";
const DOT_COMMAND: &str = ".echo local";

/// `steer_wait`: blocks until the session gets a new message, up to `WAIT_LIMIT`.
struct SteerWait {
    started: mpsc::UnboundedSender<()>,
    outcomes: mpsc::UnboundedSender<&'static str>,
}

#[async_trait::async_trait]
impl Toolset for SteerWait {
    fn name(&self) -> &str {
        "steer"
    }

    fn tools(&self) -> Vec<ToolSpec> {
        vec![ToolSpec {
            name: "wait".into(),
            description: "Wait until a new message arrives".into(),
            input_schema: json!({"type": "object"}),
            idempotent_hint: false,
            read_only_hint: true,
            cancellation_guarantee: CancellationGuarantee::Cooperative,
            timeout_secs: Some(0),
            meta: None,
        }
        .with_stop_on_new_message()]
    }

    async fn invoke(
        &self,
        _tool: &str,
        _args: Value,
        _cancel: CancellationToken,
    ) -> Result<Value, ToolInvokeError> {
        Err(ToolInvokeError::Recoverable(
            "steer_wait needs its invocation context".into(),
        ))
    }

    async fn invoke_with_context(
        &self,
        invocation: ToolInvocation,
    ) -> Result<Value, ToolInvokeError> {
        let _ = self.started.send(());
        let stopped_by = tokio::select! {
            _ = invocation.context.new_message.cancelled() => "new_message",
            _ = tokio::time::sleep(WAIT_LIMIT) => "limit",
        };
        let _ = self.outcomes.send(stopped_by);
        Ok(json!({"status": "running", "stopped_by": stopped_by}))
    }
}

/// Call the wait tool first; after any tool result, report the user texts the
/// request carried and finish.
fn model(requests: mpsc::UnboundedSender<Vec<String>>) -> AgentCallFn {
    Arc::new(move |input, config, _abort| {
        let after_tool = input.tool_calls.is_some();
        let user_texts = harnx_runtime::config::input::build_messages(input, config)
            .unwrap()
            .iter()
            .filter(|message| message.role.is_user())
            .map(|message| message.content.to_text())
            .collect::<Vec<_>>();
        let requests = requests.clone();
        Box::pin(async move {
            if !after_tool {
                let call = ToolCall::new("steer_wait".into(), json!({}), Some("wait".into()), None);
                return Ok((String::new(), None, vec![call], Default::default()));
            }
            let _ = requests.send(user_texts);
            Ok(("done".into(), None, vec![], Default::default()))
        })
    })
}

fn configure(root: &Path, broker: &SharedNatsServer) -> GlobalConfig {
    for dir in ["agents", "clients", "nats_servers"] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
    }
    std::fs::write(root.join("config.yaml"), "model: openai:test-model\n").unwrap();
    std::fs::write(
        root.join("clients/openai.yaml"),
        "type: openai\napi_key: sk-test\nmodels:\n- name: test-model\n  type: chat\n  max_input_tokens: 100000\n",
    )
    .unwrap();
    std::fs::write(
        root.join(format!("nats_servers/{CLUSTER}.yaml")),
        format!("url: {}\ntoken: {}\n", broker.url, broker.token),
    )
    .unwrap();
    std::fs::write(
        root.join(format!("agents/{AGENT}.md")),
        "---\nmodel: openai:test-model\nuse_tools: [steer_wait]\n---\nWait for follow-ups\n",
    )
    .unwrap();
    let config = Arc::new(ConfigLock::new(
        Config::load_from_file(&root.join("config.yaml")).unwrap(),
    ));
    {
        let mut cfg = config.write();
        cfg.remote_agent = Some((AGENT.into(), CLUSTER.into()));
        cfg.nats_routing = harnx_runtime::config::NatsRouting::Cluster(CLUSTER.into());
        cfg.session = Some(harnx_runtime::config::session::new(&cfg, SESSION, None).unwrap());
    }
    config
}

async fn next<T>(receiver: &mut mpsc::UnboundedReceiver<T>, what: &str) -> T {
    tokio::time::timeout(WAIT, receiver.recv())
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
        .unwrap_or_else(|| panic!("channel closed waiting for {what}"))
}

fn user_rows_with<'a>(
    entries: &'a [(u64, SessionLogEntry)],
    needle: &'a str,
) -> impl Iterator<Item = u64> + 'a {
    entries.iter().filter_map(move |(seq, entry)| match entry {
        SessionLogEntry::Message { role, content, .. }
            if *role == MessageRole::User && content.to_text().contains(needle) =>
        {
            Some(*seq)
        }
        _ => None,
    })
}

/// Broker, worker, wait tool and an attached busy TUI. Dropping it stops the
/// worker and tool and restores the broker environment.
struct BusyHarness {
    tui: Tui,
    session: NatsSession,
    log: NatsSessionLog,
    waits_started: mpsc::UnboundedReceiver<()>,
    wait_outcomes: mpsc::UnboundedReceiver<&'static str>,
    requests: mpsc::UnboundedReceiver<Vec<String>>,
    _worker: AbortOnDropHandle<anyhow::Result<()>>,
    _tool: AbortOnDropHandle<anyhow::Result<()>>,
    /// The shared broker stops when its last handle drops.
    _broker: SharedNatsServer,
    prior_env: [Option<OsString>; 3],
}

impl Drop for BusyHarness {
    fn drop(&mut self) {
        restore_broker_env(&self.prior_env);
    }
}

impl BusyHarness {
    /// Caller holds `ENV_LOCK` and a `TestEnvironment` for the harness lifetime.
    async fn start(root: &Path) -> Self {
        let broker = harnx_runtime::nats_local_server::ensure_shared_server()
            .await
            .unwrap();
        let config = configure(root, &broker);
        let scope = ServerScope::new();
        let prior_env = set_broker_env(&scope, &broker);
        let snapshot = config.read().clone();
        let client = snapshot.nats_client(CLUSTER).await.unwrap();
        let js = snapshot.nats_jetstream(CLUSTER).await.unwrap();
        js.query_account().await.unwrap();
        let (started, waits_started) = mpsc::unbounded_channel();
        let (outcomes, wait_outcomes) = mpsc::unbounded_channel();
        let tool = start_toolset(&broker, scope, SteerWait { started, outcomes }, &js).await;
        let (requests_tx, requests) = mpsc::unbounded_channel();
        let mut ready = client
            .subscribe(harnx_runtime::nats_worker::worker_ready_subject(CLUSTER))
            .await
            .unwrap();
        let worker = tokio::spawn(run_worker_daemon(
            config.clone(),
            WorkerDaemonConfig::new(CLUSTER, "busy-attachment-worker"),
            Some(model(requests_tx)),
            None,
        ));
        tokio::time::timeout(WAIT, futures_util::StreamExt::next(&mut ready))
            .await
            .expect("worker ready")
            .unwrap();
        let (session, log, mut tui) = attached_tui(&config, CLUSTER, AGENT, SESSION, js).await;
        tui.app.llm_busy = true;
        Self {
            tui,
            session,
            log,
            waits_started,
            wait_outcomes,
            requests,
            _worker: AbortOnDropHandle::new(worker),
            _tool: AbortOnDropHandle::new(tool),
            _broker: broker,
            prior_env,
        }
    }

    /// Start the harness and wait until the worker's turn is in its wait.
    async fn waiting(root: &Path) -> Self {
        let mut harness = Self::start(root).await;
        harness.session.enqueue_text(START).await.unwrap();
        next(&mut harness.waits_started, "the wait to start").await;
        harness
    }

    async fn entries_after_turn_end(&self) -> Vec<(u64, SessionLogEntry)> {
        tokio::time::timeout(WAIT, async {
            loop {
                let entries = self.log.load_events_async().await.unwrap();
                if entries
                    .iter()
                    .any(|(_, entry)| matches!(entry, SessionLogEntry::TurnEnd { .. }))
                {
                    return entries;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("the turn finishes")
    }
}

/// Paste a large body (it becomes paste-1.txt), type `text` and press Enter
/// while the turn is busy. Returns the attachment temp dir.
async fn send_busy_paste(tui: &mut Tui, text: &str) -> std::path::PathBuf {
    let body = (0..20)
        .map(|line| format!("{MARKER} line {line}\n"))
        .collect::<String>();
    tui.handle_paste(body).await;
    assert_eq!(
        tui.app.attachments.len(),
        1,
        "the paste became an attachment"
    );
    assert_eq!(tui.app.paste_count, 1);
    let attachment_dir = tui.app.attachment_dir.clone().expect("attachment temp dir");
    tui.set_input_text(text);
    tui.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .await
        .unwrap();
    attachment_dir
}

/// The pasted attachment is still a queued local draft: composer text,
/// attachment, temp files and both fallback copies are intact.
async fn assert_kept_as_local_draft(tui: &Tui, text: &str, attachment_dir: &Path) {
    let pending = tui.app.pending_message.clone().expect("local fallback");
    assert_eq!(pending.text, text);
    assert_eq!(pending.attachments.len(), 1);
    let shared = tui.shared_pending_message.lock().await.clone();
    assert_eq!(shared.expect("shared fallback").text, text);
    assert_eq!(tui.app.input.lines().join("\n"), text, "draft retained");
    assert_eq!(tui.app.attachments.len(), 1, "composer attachment retained");
    assert_eq!(tui.app.attachment_dir.as_deref(), Some(attachment_dir));
    assert!(
        pending.attachments[0].path.exists(),
        "files kept for fallback"
    );
    assert!(
        !tui.app
            .transcript
            .iter()
            .any(|item| matches!(item, TranscriptItem::AttachmentHeader(_))),
        "nothing was shown as sent"
    );
}

/// Whether the transcript lists `paste-1.txt` with a preview of its body. The
/// preview is read from the temp file, so it proves rendering ran first.
fn shows_sent_paste(tui: &Tui) -> bool {
    let transcript = &tui.app.transcript;
    let has = |want: fn(&TranscriptItem) -> bool| transcript.iter().any(want);
    has(|item| matches!(item, TranscriptItem::AttachmentHeader(text) if text == "Attachments (1)"))
        && has(|item| matches!(item, TranscriptItem::AttachmentItem(name) if name == "paste-1.txt"))
        && has(
            |item| matches!(item, TranscriptItem::AttachmentPreviewLine(line) if line.contains(MARKER)),
        )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn busy_attachment_follow_up_wakes_wait_and_reaches_model() {
    harnx_core::require_nextest();
    let root = tempfile::tempdir().unwrap();
    let _lock = ENV_LOCK.lock().await;
    let _env = TestEnvironment::set(root.path());
    let mut harness = BusyHarness::waiting(root.path()).await;

    let attachment_dir = send_busy_paste(&mut harness.tui, CAPTION).await;
    // The send committed durably: no local fallback that could replay it at
    // turn end, and no stale attachments left in the composer.
    let tui = &harness.tui;
    assert!(tui.app.pending_message.is_none(), "no local fallback copy");
    assert!(tui.shared_pending_message.lock().await.is_none());
    assert!(
        tui.app.attachments.is_empty(),
        "composer attachments cleared"
    );
    assert!(tui.app.attachment_dir.is_none());
    assert_eq!(tui.app.paste_count, 0, "paste numbering restarts");
    assert!(shows_sent_paste(tui), "sent attachment and preview shown");
    assert!(!attachment_dir.exists(), "temp dir removed after commit");

    let outcome = next(&mut harness.wait_outcomes, "the wait to end").await;
    assert_eq!(outcome, "new_message", "the attachment send woke the wait");
    let texts = next(&mut harness.requests, "the model's next request").await;
    let carried = texts.iter().filter(|text| text.contains(MARKER)).count();
    assert_eq!(
        carried, 1,
        "the paste body reached the model once: {texts:?}"
    );
    assert!(
        texts.iter().any(|text| text.contains(CAPTION)),
        "the caption reached the model: {texts:?}"
    );

    let entries = harness.entries_after_turn_end().await;
    let rows = user_rows_with(&entries, MARKER).collect::<Vec<_>>();
    assert_eq!(rows.len(), 1, "one durable row for the follow-up");
    let turn_end = entries
        .iter()
        .find_map(|(seq, entry)| matches!(entry, SessionLogEntry::TurnEnd { .. }).then_some(*seq))
        .unwrap();
    assert!(
        rows[0] < turn_end,
        "the follow-up landed inside the running turn"
    );
}

/// Dot commands run in the frontend: with a live target that would accept
/// the message, a busy dot command with an attachment still stays local and
/// appends nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn busy_dot_command_with_attachment_stays_local() {
    harnx_core::require_nextest();
    let root = tempfile::tempdir().unwrap();
    let _lock = ENV_LOCK.lock().await;
    let _env = TestEnvironment::set(root.path());
    let mut harness = BusyHarness::waiting(root.path()).await;

    let attachment_dir = send_busy_paste(&mut harness.tui, DOT_COMMAND).await;
    assert_kept_as_local_draft(&harness.tui, DOT_COMMAND, &attachment_dir).await;
    let entries = harness.log.load_events_async().await.unwrap();
    assert_eq!(
        user_rows_with(&entries, MARKER).count(),
        0,
        "nothing appended to the session"
    );
    assert!(
        harness.wait_outcomes.try_recv().is_err(),
        "the wait keeps running"
    );
    harness.tui.cleanup_attachments();
}

/// A send that fails before the message is stored keeps everything for the
/// turn-end fallback: draft text, attachment, temp files and queued copy.
#[tokio::test]
async fn busy_attachment_send_failure_keeps_draft_and_files() {
    let config = crate::tests::test_config();
    let mut tui = Tui::init(&config).await.unwrap();
    tui.active_remote_session = Some(("unreachable".into(), "no-such-cluster".into()));
    tui.app.llm_busy = true;
    let attachment_dir = send_busy_paste(&mut tui, CAPTION).await;
    assert_kept_as_local_draft(&tui, CAPTION, &attachment_dir).await;
    assert!(attachment_dir.exists(), "temp dir retained");
    assert_eq!(tui.app.paste_count, 1);
    tui.cleanup_attachments();
}
