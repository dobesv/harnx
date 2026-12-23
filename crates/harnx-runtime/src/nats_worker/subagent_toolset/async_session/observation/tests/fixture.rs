use super::*;
use crate::nats_session_log::NatsSessionLog;
use crate::nats_session_metadata::SessionMetadataStore;
use crate::nats_test_common::{spawn_nats_server, NatsServerHandle};
use crate::nats_worker::subagent_toolset::{SubagentNats, SubagentSessionRoute};
use harnx_core::{
    message::{MessageContent, MessageRole},
    session::SessionLogEntry,
};
use harnx_toolset::ToolRequest;
use harnx_toolset_server::invocation_journal::InvocationJournal;
use std::sync::Arc;
use std::time::Duration;

/// A distinct parent scope per fixture instance; see `configured`.
fn unique_parent() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!("trusted-parent-{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

/// The budget of a wait that is meant to expire. It always runs to the end, so
/// it is short, but the first observation has to fit in it on a machine where
/// broker reads take many times their idle cost.
pub(super) const EXPIRING_WAIT_SECS: u64 = 5;

/// Progress cadence overrides for `Fixture::configured_cadence`: the
/// heartbeat and poll the watcher's reporter uses, and the watcher's
/// per-pass durable-scan bound. `None` keeps the fixture's fast default.
pub(super) struct Cadence {
    pub(super) heartbeat: Option<Duration>,
    pub(super) poll: Option<Duration>,
    pub(super) watcher_pass_limit: Option<Duration>,
}

pub(super) struct Fixture {
    pub(super) server: NatsServerHandle,
    pub(super) js: async_nats::jetstream::Context,
    pub(super) toolset: SubagentToolset,
    pub(super) journal: InvocationJournal,
    pub(super) request: ToolRequest,
    pub(super) log: NatsSessionLog,
}

impl Fixture {
    pub(super) async fn new() -> Result<Self> {
        Self::configured("helper", "observe", "child-1").await
    }

    /// [`Fixture::new`] whose child session already exists with a stream of
    /// its own when the prompt is sent, for the tests that delete single
    /// messages from the child's log: a shared cohort stream refuses that.
    /// The send finds the record and keeps its layout.
    ///
    /// The record carries no parent link or other creation metadata a send
    /// would write, so a test that needs the child's creation metadata must
    /// not use this.
    pub(super) async fn legacy() -> Result<Self> {
        let fixture = Self::new().await?;
        let initializer = crate::SessionInitializer::named("helper", Default::default())
            .with_log_layout(crate::session_log_layout::SessionLogLayout::Legacy)?;
        crate::nats_session::create_or_read_session_metadata(
            &SessionMetadataStore::ensure(&fixture.js, 1).await?,
            "child-1",
            &initializer,
        )
        .await?;
        Ok(fixture)
    }

    pub(super) async fn configured(agent: &str, cluster: &str, session_id: &str) -> Result<Self> {
        Self::configured_cadence(
            agent,
            cluster,
            session_id,
            Cadence {
                heartbeat: None,
                poll: None,
                watcher_pass_limit: None,
            },
        )
        .await
    }

    /// Progress cadence (heartbeat, poll) and the watcher's per-pass
    /// durable-scan bound, for the long-horizon watcher test: a pass bound
    /// far below the poll cadence lets a bind-to-terminal span of many
    /// budget lifetimes run in milliseconds instead of sleeping out the
    /// 10 s default.
    pub(super) async fn configured_cadence(
        agent: &str,
        cluster: &str,
        session_id: &str,
        cadence: Cadence,
    ) -> Result<Self> {
        let Cadence {
            heartbeat,
            poll,
            watcher_pass_limit,
        } = cadence;
        let server = spawn_nats_server()
            .await?
            .context("nats-server required for observer tests")?;
        let js = async_nats::jetstream::new(async_nats::connect(server.url()).await?);
        let metadata = SessionMetadataStore::ensure(&js, 1).await?;
        let toolset = SubagentToolset::new(
            agent,
            SubagentSessionRoute::new(cluster, crate::SessionActivationRoute::ClusterShared),
            SubagentNats::new(js.client().clone(), js.clone(), metadata, 1),
        )
        // Fast progress cadence for the watcher tests; harmless for the
        // observer-only tests, which never read progress events.
        .with_progress_heartbeat(heartbeat.unwrap_or(Duration::from_millis(20)))
        .with_progress_poll(poll.unwrap_or(Duration::from_millis(50)));
        let toolset = match watcher_pass_limit {
            Some(limit) => toolset.with_watcher_pass_limit(limit),
            None => toolset,
        };
        let request = ToolRequest {
            user_id: None,
            input_responses: None,
            request_state: None,
            operation_id: "operation".into(),
            call_id: "original-prompt".into(),
            tool: "session_send".into(),
            args: json!({"message": "original", "session_id": session_id}),
            run_context: Some(crate::nats_session::test_support::inherited_tool_context()),
            // Unique per fixture: the watcher registry is process-global, so
            // two fixtures sharing a parent scope would share (and shadow)
            // watchers when tests run in one process.
            parent_session_id: Some(unique_parent()),
            parent_agent: None,
            parent_local_session_id: None,
            replay: None,
            tool_call_id: None,
            tool_round: Some(1),
            capabilities: Default::default(),
        };
        let journal = InvocationJournal::ensure(&js, 1).await?;
        journal
            .record(&request, ("session_send", agent, "server"))
            .await?;
        // Use the same canonical namespacing helper as production, not a guess
        // about the storage encoding of agent and local session IDs.
        let log = NatsSessionLog::new_with_replicas(
            js.clone(),
            harnx_core::session_identity::session_key(Some(agent), session_id),
            1,
        )
        .with_replicas(1);
        Ok(Self {
            server,
            js,
            toolset,
            journal,
            request,
            log,
        })
    }

    pub(super) fn wait_context(&self) -> ToolInvocationContext {
        ToolInvocationContext {
            call_id: "wait-call".into(),
            invoking_session_id: self.request.parent_session_id.clone(),
            ..Default::default()
        }
    }

    pub(super) fn send_context(&self) -> ToolInvocationContext {
        ToolInvocationContext {
            call_id: self.request.call_id.clone(),
            invoking_session_id: self.request.parent_session_id.clone(),
            run_context: self.request.run_context.clone(),
            checkpoint_store: Some(Arc::new(self.journal.checkpoint_store(&self.request))),
            partial_result_store: Some(Arc::new(self.journal.partial_result_store(&self.request))),
            ..Default::default()
        }
    }

    pub(super) async fn dispatch(&self) -> Result<dispatch::DispatchedPrompt> {
        Ok(dispatch::dispatch_send(
            &self.toolset,
            self.request.args.clone(),
            CancellationToken::new(),
            self.send_context(),
        )
        .await?
        .0)
    }

    pub(super) async fn poll(&self, options: Value) -> Result<Value> {
        Ok(wait(
            &self.toolset,
            self.wait_args(options),
            CancellationToken::new(),
            self.wait_context(),
        )
        .await?)
    }

    /// One complete observation, repair included, however long the broker
    /// takes: a message is already waiting for the caller, so the wait stops
    /// where it would first sleep. For tests about what a wait reports
    /// rather than when it expires.
    pub(super) async fn observe_once(
        &self,
        options: Value,
        context: ToolInvocationContext,
    ) -> Result<Value> {
        context.new_message.cancel();
        let args = self.wait_args(options);
        Ok(wait(&self.toolset, args, CancellationToken::new(), context).await?)
    }

    /// Status of the prompt through `session_load`, the no-wait path: it
    /// never repairs, activates or polls.
    pub(super) async fn status(&self) -> Result<Value> {
        Ok(self
            .toolset
            .session_load(json!({
                "session_id": self.request.args["session_id"],
                "prompt_id": self.request.call_id,
            }))
            .await?)
    }

    pub(super) fn wait_args(&self, options: Value) -> Value {
        let mut args = json!({"session_id": self.request.args["session_id"], "prompt_id": self.request.call_id});
        args.as_object_mut()
            .expect("object")
            .extend(options.as_object().expect("wait options object").clone());
        args
    }

    pub(super) async fn append(&self, entry: SessionLogEntry) -> Result<u64> {
        self.log.append_event_async(&entry).await
    }

    pub(super) async fn activation_count(&self) -> Result<u64> {
        let mut stream = self.js.get_stream("WORK_NOTIFY_observe").await?;
        Ok(stream.info().await?.state.messages)
    }
}

pub(super) fn make_toolset(
    js: &async_nats::jetstream::Context,
    metadata: SessionMetadataStore,
) -> SubagentToolset {
    SubagentToolset::new(
        "helper",
        SubagentSessionRoute::new("observe", crate::SessionActivationRoute::ClusterShared),
        SubagentNats::new(js.client().clone(), js.clone(), metadata, 1),
    )
}

pub(super) fn message(id: &str, role: MessageRole, text: &str) -> SessionLogEntry {
    SessionLogEntry::Message {
        id: Some(id.into()),
        role,
        content: MessageContent::Text(text.into()),
        timestamp: None,
        fence_token: None,
    }
}

pub(super) fn end(through_seq: u64) -> SessionLogEntry {
    SessionLogEntry::TurnEnd {
        context_tokens: None,
        through_seq,
        fence_token: 0,
        timestamp: None,
        usage: None,
    }
}

/// A `ToolCalls` entry announcing one call.
pub(super) fn tool_calls(call_id: &str, name: &str) -> SessionLogEntry {
    SessionLogEntry::ToolCalls {
        text: String::new(),
        thought: None,
        calls: vec![harnx_core::tool::ToolCall {
            id: Some(call_id.into()),
            name: name.into(),
            arguments: json!({}),
            thought_signature: None,
            reasoning_provenance: None,
        }],
        timestamp: None,
        fence_token: None,
    }
}

pub(super) async fn block(f: &Fixture) -> Result<()> {
    f.append(tool_calls("approval-tool", "danger")).await?;
    f.append(SessionLogEntry::HitlApprovalRequested {
        tool_call_id: "approval-tool".into(),
        summary: "approve?".into(),
        fence_token: 0,
    })
    .await?;
    Ok(())
}

/// A tool round the worker has fully answered.
pub(super) async fn settled_round(f: &Fixture, call_id: &str) -> Result<()> {
    f.append(tool_calls(call_id, "ping")).await?;
    f.append(SessionLogEntry::ToolResults {
        handoff_selection: None,
        results: vec![],
        timestamp: None,
    })
    .await?;
    Ok(())
}

/// What a mid-turn compaction appends: the marker, a copy of the prompt, and
/// a copy of each kept tool round. There is no `TurnEnd`.
pub(super) async fn compaction_layout(f: &Fixture) -> Result<()> {
    f.append(SessionLogEntry::Compress {
        prompt: "summary".into(),
    })
    .await?;
    f.append(message("original-prompt", MessageRole::User, "original"))
        .await?;
    settled_round(f, "kept-call").await
}

pub(super) fn serialized(value: &Value) -> usize {
    serde_json::to_vec(value).unwrap().len()
}

pub(super) fn assert_pending(value: &Value, wait_expired: bool) {
    assert_eq!(value["status"], "pending");
    assert_eq!(value["terminal"], false);
    assert_eq!(value["wait_expired"], wait_expired);
}

pub(super) fn assert_unprovable(value: &Value, wait_expired: bool) {
    assert_eq!(value["status"], "unknown");
    assert_eq!(value["wait_expired"], wait_expired);
    assert_eq!(value["observation"]["error"], "live_state_unprovable");
}

pub(super) async fn assert_initial_dispatch_unchanged(f: &Fixture) -> Result<()> {
    assert_eq!(f.activation_count().await?, 1);
    assert_eq!(f.log.load_events_latest_async().await?.len(), 1);
    Ok(())
}
