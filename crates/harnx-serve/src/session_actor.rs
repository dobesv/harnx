#![allow(dead_code)]

use crate::local_events::{LocalEvent, LocalEventSender};
use crate::local_observer::LocalObserver;

#[path = "session_actor_test_executor.rs"]
mod test_executor;
#[path = "session_actor_test_log.rs"]
mod test_log;

mod cancellation;
mod compaction;
mod control;
mod handoff;
mod history;
mod hitl_exact;
mod hitl_legacy;
mod interaction;
mod registry;
mod snapshot;
mod surface_action;
mod web_address;

pub use crate::session_actor_types::*;
pub(crate) use handoff::lookup_identity_for_tests;
pub use registry::SessionRegistry;
pub use test_log::load_test_session_messages;

use crate::ag_ui::{derive_thread_id, AgUiSink};
use crate::transcript_snapshot::HistorySnapshot;
use ag_ui_core::{
    event::{BaseEvent, Event, RunErrorEvent, RunFinishedEvent, RunStartedEvent},
    types::ids::{MessageId, RunId, ThreadId},
};
use anyhow::Context;
use chrono::{DateTime, Utc};
use dashmap::DashMap;
use futures::FutureExt;
use harnx_core::{
    abort::{create_abort_signal, AbortSignal},
    tool::ToolResult,
};
use harnx_runtime::{
    config::{self, Config, ConfigLock, GlobalConfig, SessionAttachmentPath},
    local_orchestrator::{activation_route_for_cluster, LocalWorkerSupervisor},
    AgentCallFn, AgentLoopContext, NatsSession, NatsSessionConfig, OnToolRoundFn,
};
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::{
    sync::{mpsc, Mutex},
    time::{sleep_until, Instant, Sleep},
};
use tokio_util::task::AbortOnDropHandle;

const COMMAND_BUFFER: usize = 32;
const BROADCAST_BUFFER: usize = 64;
const FAR_FUTURE_SECS: u64 = 365 * 24 * 60 * 60;

type SessionMap = Arc<DashMap<SessionKey, SessionHandle>>;

static NEXT_ACTOR_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone)]
struct SessionActorConfig {
    base_config: Config,
    call_fn: Option<AgentCallFn>,
    /// One supervisor shared by every actor in this long-lived server.
    local_worker: Arc<Mutex<Option<LocalWorkerSupervisor>>>,
}

struct RunFinished {
    handoff: handoff::HandoffPreparation,
    limits: Option<harnx_runtime::nats_session_metadata::RunLimitsRecord>,
    run_id: RunId,
    result: anyhow::Result<harnx_runtime::LoopResult>,
    sink: Arc<BroadcastEventSender>,
    thread_id: ThreadId,
    attachment_refs: Vec<String>,
}

struct HitlApprovalFinished {
    result: Result<bool, String>,
    reply: tokio::sync::oneshot::Sender<Result<bool, String>>,
}

struct ActorTurnParams {
    handoff: handoff::HandoffPreparation,
    admitted: Option<crate::session_actor_types::PromptReceipt>,
    prompt_config: GlobalConfig,
    call_fn: Option<AgentCallFn>,
    abort_signal: AbortSignal,
    inject_rx: Option<mpsc::Receiver<String>>,
    working_dir: Option<std::path::PathBuf>,
    event_tx: LocalEventSender,
    text: String,
    attachment_refs: Vec<String>,
    sink: Arc<BroadcastEventSender>,
    local_worker: Arc<Mutex<Option<LocalWorkerSupervisor>>>,
    key: SessionKey,
}

struct SessionActor {
    key: SessionKey,
    actor_id: u64,
    registry: SessionMap,
    rx: mpsc::Receiver<SessionCommand>,
    broadcast_tx: LocalEventSender,
    subscribers: usize,
    state: SessionState,
    pending: VecDeque<PendingPrompt>,
    active_run: Option<ActiveRun>,
    /// Read-only reconnect follower, releasable when its last subscriber leaves.
    following_external: bool,
    run_done_tx: mpsc::Sender<RunFinished>,
    run_done_rx: mpsc::Receiver<RunFinished>,
    hitl_approval_done_tx: mpsc::Sender<HitlApprovalFinished>,
    hitl_approval_done_rx: mpsc::Receiver<HitlApprovalFinished>,
    /// In-flight turn task, aborted on drop so a panicking or stopping actor doesn't leak it.
    /// Dropping the actor requests cancellation via `JoinHandle::abort`: the task is dropped at
    /// its next await, so a pending write may be dropped rather than completed, and a replacement
    /// actor can overlap until this task actually terminates. That bounds the double-writer window
    /// (issue #1468) but isn't a strict single-writer guarantee. That would need a registry-side
    /// join or actor-mediated writes.
    run_done_task: Option<AbortOnDropHandle<()>>,
    reap_ttl: Duration,
    reap_deadline: Option<Instant>,
    observer: Option<Arc<LocalObserver>>,
    history_warnings: Vec<String>,
    /// Lease sample from the last durable read: a worker is running a turn this
    /// server never started.
    worker_active: bool,
    web_address: web_address::WebAddress,
    actor_config: SessionActorConfig,
}

#[derive(Default)]
struct LoadedHistorySnapshot {
    observer: Option<Arc<LocalObserver>>,
    warnings: Vec<String>,
    state: Option<SessionState>,
}

/// The session state the durable log implies for a session with no run of this
/// server's own: an approval gate it is parked at, the `Cancel` that stopped
/// its turn, or input still waiting for a worker. Deriving it here makes state survive
/// a history refresh, an actor reap and a server restart alike — the log is
/// the authority, and this actor only ever caches its answer.
fn derive_state_from_log(
    entries: Option<&[(u64, harnx_core::session::SessionLogEntry)]>,
) -> SessionState {
    let Some(entries) = entries else {
        return SessionState::Idle;
    };
    // `pending_prompt_seq` replays the log's mutations, so resolve it once per
    // read and hand every predicate the same answer.
    let prompt_seq = harnx_core::session_reconstruct::pending_prompt_seq(entries);
    derive_state_from_prompt(entries, prompt_seq)
}

/// [`derive_state_from_log`]'s body, with the pending prompt already resolved
/// so a read that needs the prompt sequence anyway does not pay for it twice.
fn derive_state_from_prompt(
    entries: &[(u64, harnx_core::session::SessionLogEntry)],
    prompt_seq: Option<u64>,
) -> SessionState {
    // A Cancel ends its approval gate, but input admitted after it is pending
    // work for a new turn. Don't report that input as already interrupted.
    if prompt_seq.is_none() && harnx_core::session_reconstruct::current_turn_is_cancelled(entries) {
        return SessionState::Interrupted {
            cancel_seq: harnx_core::session_reconstruct::last_terminator_seq(entries),
        };
    }
    if let Some(metadata) = crate::ag_ui::derive_hitl_interrupt_outcome(entries)
        .or_else(|| crate::ag_ui_interactions::pending_outcome(entries))
    {
        return SessionState::AwaitingApproval {
            pending: Box::new(PendingInterrupt { metadata }),
        };
    }
    if prompt_seq.is_some() {
        SessionState::Pending
    } else {
        SessionState::Idle
    }
}

/// The state one durable read implies for a session with no run of this
/// server's own, judged at `now`: [`derive_state_from_log`]'s answer, plus the
/// pending input that no worker can still be running, reported as stalled.
/// Every reader derives this the same way — a session/get on any replica, and
/// this actor after a follow failure — so the answer never depends on which
/// replica is asked or what it cached. `prompt_seq` is the read's resolved
/// `pending_prompt_seq`, shared with the load path that already replayed the
/// log's mutations for it.
fn derive_state_from_read(
    entries: Option<&[(u64, harnx_core::session::SessionLogEntry)]>,
    worker_active: bool,
    prompt_seq: Option<u64>,
    prompt_admitted_at: Option<DateTime<Utc>>,
    lease_acquisition_timeout: Duration,
    now: DateTime<Utc>,
) -> SessionState {
    let Some(entries) = entries else {
        return SessionState::Idle;
    };
    let mut state = derive_state_from_prompt(entries, prompt_seq);
    if state == SessionState::Pending {
        if let Some(stalled) = crate::stalled_turn::stalled_turn(&crate::stalled_turn::StallRead {
            entries,
            worker_active,
            prompt_seq,
            prompt_admitted_at,
            now,
            lease_acquisition_timeout,
        }) {
            state = SessionState::Stalled {
                prompt_seq: stalled.prompt_seq,
                reason: stalled.reason,
            };
        }
    }
    state
}

fn spawn_session_actor(
    key: SessionKey,
    registry: SessionMap,
    reap_ttl: Duration,
    actor_config: SessionActorConfig,
) -> SessionHandle {
    let (actor, handle) = make_session_actor(key, registry, reap_ttl, actor_config);
    tokio::spawn(actor.start());
    handle
}

fn make_session_actor(
    key: SessionKey,
    registry: SessionMap,
    reap_ttl: Duration,
    actor_config: SessionActorConfig,
) -> (SessionActor, SessionHandle) {
    let (tx, rx) = mpsc::channel(COMMAND_BUFFER);
    let broadcast_tx = LocalEventSender::channel(BROADCAST_BUFFER);
    let (run_done_tx, run_done_rx) = mpsc::channel(COMMAND_BUFFER);
    let (hitl_approval_done_tx, hitl_approval_done_rx) = mpsc::channel(COMMAND_BUFFER);
    let actor_id = NEXT_ACTOR_ID.fetch_add(1, Ordering::Relaxed);
    let handle = SessionHandle {
        tx: tx.clone(),
        actor_id,
    };
    let web_address = web_address::WebAddress::new(&actor_config.base_config);
    let actor = SessionActor {
        key,
        actor_id,
        registry,
        rx,
        broadcast_tx,
        subscribers: 0,
        state: SessionState::Idle,
        pending: VecDeque::new(),
        active_run: None,
        following_external: false,
        run_done_tx,
        run_done_rx,
        hitl_approval_done_tx,
        hitl_approval_done_rx,
        run_done_task: None,
        reap_ttl,
        reap_deadline: None,
        observer: None,
        history_warnings: Vec::new(),
        worker_active: false,
        web_address,
        actor_config,
    };
    (actor, handle)
}

/// Manual cancellation completes normally; deadline receipts remain errors.
fn check_admitted_turn_result(
    result: anyhow::Result<harnx_runtime::NatsTurnResult>,
) -> anyhow::Result<harnx_runtime::LoopResult> {
    let turn = result?;
    if let Some(message) = turn.error {
        if harnx_runtime::parse_timeout_terminal(&message).is_some() {
            anyhow::bail!("run deadline expired: {message}");
        }
        if !turn.was_cancelled {
            anyhow::bail!(message);
        }
    }
    Ok(harnx_runtime::LoopResult::Completed)
}
async fn run_actor_turn(params: ActorTurnParams) -> anyhow::Result<harnx_runtime::LoopResult> {
    if let Some(call_fn) = params.call_fn {
        return test_executor::run_local_test_turn(test_executor::LocalTestTurnParams {
            handoff: params.handoff,
            prompt_config: params.prompt_config,
            call_fn,
            abort_signal: params.abort_signal,
            inject_rx: params
                .inject_rx
                .expect("test executor must have an injection receiver"),
            working_dir: params.working_dir,
            event_tx: params.event_tx,
            text: params.text,
            attachment_refs: params.attachment_refs,
            sink: params.sink,
        })
        .await;
    }

    let event_sink = snapshot::turn_event_sink(&params);
    // Nested NATS follow futures exceed the debug-build actor stack when inline.
    Box::pin(run_nats_actor_turn(params, event_sink)).await
}

async fn run_nats_actor_turn(
    params: ActorTurnParams,
    sink: Arc<dyn harnx_runtime::nats_session::ObservedEventSink>,
) -> anyhow::Result<harnx_runtime::LoopResult> {
    let abort_signal = params.abort_signal.clone();
    let session = match open_actor_nats_session(
        &params.prompt_config,
        &params.local_worker,
        params.key.clone(),
        params.abort_signal,
    )
    .await
    {
        Err(_) if abort_signal.aborted() => return Ok(harnx_runtime::LoopResult::Completed),
        result => result?,
    };
    if let Some(admitted) = params.admitted {
        let result = match admitted {
            crate::session_actor_types::PromptReceipt::Local(receipt) => {
                session
                    .follow_observed_prompt(*receipt, sink, None, Default::default())
                    .await
            }
            crate::session_actor_types::PromptReceipt::Remote(receipt) => {
                session
                    .follow_admitted_prompt(receipt, sink, None, None, Default::default())
                    .await
            }
        };
        return check_admitted_turn_result(result);
    }
    let input = build_input(&params.prompt_config, &params.text, &params.attachment_refs)?;
    let attachments_dir = if params.attachment_refs.is_empty() {
        None
    } else {
        Some(
            Config::session_attachments_dir(SessionAttachmentPath {
                agent_name: params.key.agent(),
                session_id: params.key.session(),
            })
            .context("invalid session ID for attachment lookup")?,
        )
    };
    if params.key.cluster() == harnx_runtime::config::LOCAL_CLUSTER_KEY {
        let receipt = session
            .clone()
            .with_external_admission()
            .admit_observed_input(&input, attachments_dir.as_deref())
            .await?;
        check_admitted_turn_result(
            session
                .follow_observed_prompt(receipt, sink, None, Default::default())
                .await,
        )
    } else {
        session
            .with_external_admission()
            .run_turn_input(&input, attachments_dir.as_deref(), sink, None)
            .await
            .map(|_| harnx_runtime::LoopResult::Completed)
    }
}

async fn run_actor_turn_supervised(
    params: ActorTurnParams,
) -> anyhow::Result<harnx_runtime::LoopResult> {
    let deadline = if params.call_fn.is_some() {
        let limits = params
            .prompt_config
            .read()
            .run_context
            .clone()
            .ok_or_else(|| {
                anyhow::anyhow!("injected executor admission could not resolve run policy")
            })?;
        limits.deadline
    } else {
        None
    };
    // This future includes the injected executor path; keep its large state off the supervisor stack.
    let body = std::panic::AssertUnwindSafe(Box::pin(run_actor_turn(params))).catch_unwind();
    let result = match deadline {
        Some(deadline) => tokio::time::timeout(
            deadline
                .signed_duration_since(Utc::now())
                .to_std()
                .unwrap_or_default(),
            body,
        )
        .await
        .map_err(|_| harnx_runtime::nats_session_metadata::run_limits::DeadlineExpired)?,
        None => body.await,
    };
    match result {
        Ok(result) => result,
        Err(payload) => {
            let message = payload
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                .unwrap_or("unknown panic");
            Err(anyhow::anyhow!("session turn task panicked: {message}"))
        }
    }
}

async fn open_actor_nats_session(
    prompt_config: &GlobalConfig,
    local_worker: &Arc<Mutex<Option<LocalWorkerSupervisor>>>,
    key: SessionKey,
    abort_signal: AbortSignal,
) -> anyhow::Result<NatsSession> {
    let activation_route =
        activation_route_for_cluster(key.cluster(), local_worker, abort_signal.clone()).await?;
    let initializer = {
        let config = prompt_config.read();
        harnx_runtime::SessionInitializer::named_from_config(key.agent(), &config)
    };
    let cluster = key.cluster().to_string();
    open_frontend_session(
        NatsSessionConfig {
            cluster: cluster.clone(),
            initializer,
            session_id: Some(key.session),
            activation_route,
        },
        prompt_config,
        abort_signal,
    )
    .await?
    .with_observer_reads_pinned(None)
    .await
    .map_err(|error| crate::sanitize_nats_session_error(&cluster, error))
}

fn test_injection_channel(
    enabled: bool,
) -> (Option<mpsc::Sender<String>>, Option<mpsc::Receiver<String>>) {
    if enabled {
        let (tx, rx) = mpsc::channel(COMMAND_BUFFER);
        (Some(tx), Some(rx))
    } else {
        (None, None)
    }
}

/// The identity stamp every serve-side path that creates session metadata
/// applies before any cluster default fills an absent owner (review C13):
/// the agent config's initializer, then the trusted request user id, then
/// its caller principals. One shared precedence, so the claim path's owner
/// stamp and the actor's admission cannot drift apart.
pub(crate) fn identity_stamped_initializer(
    agent: &str,
    config_snapshot: &harnx_runtime::config::Config,
    user_id: Option<&str>,
    user_principals: Option<&harnx_core::user_principals::UserPrincipals>,
) -> harnx_runtime::SessionInitializer {
    let initializer =
        harnx_runtime::SessionInitializer::named_from_config(agent.to_string(), config_snapshot);
    let initializer = match user_id {
        Some(user_id) => initializer.with_user_id(user_id),
        None => initializer,
    };
    match user_principals {
        Some(principals) => initializer.with_user_principals(principals),
        None => initializer,
    }
}

impl SessionActor {
    async fn prompt_config(&self) -> GlobalConfig {
        prompt_config_for_agent_session_from_global(
            &self.actor_config.base_config,
            &self.key,
            self.actor_config.call_fn.is_some(),
        )
        .await
    }

    async fn route_hitl_approval_decision(
        context: control::ControlContext,
        tool_call_id: String,
        approved: bool,
        note: Option<String>,
    ) -> anyhow::Result<bool> {
        let actor_config = &context.config;
        let key = &context.key;
        let prompt_config = prompt_config_for_agent_session_from_global(
            &actor_config.base_config,
            key,
            actor_config.call_fn.is_some(),
        )
        .await;
        // A stale resume decision cannot create a session before its first prompt
        // provides the request identity. There is nothing to decide without metadata.
        let config = prompt_config.read().clone();
        let jetstream = crate::serve_nats_jetstream(&config, key.cluster()).await?;
        let store =
            harnx_runtime::nats_session_metadata::SessionMetadataStore::ensure(&jetstream, 1)
                .await?;
        if store
            .get_for_agent(key.session(), key.agent())
            .await?
            .is_none()
        {
            return Ok(false);
        }
        let session = context.open().await?;
        session
            .decide_hitl_approval(&tool_call_id, approved, note)
            .await
    }

    fn event_context(prompt_config: GlobalConfig) -> SessionEventContext {
        SessionEventContext::new(prompt_config)
    }

    async fn start(self) {
        self.run().await;
    }

    async fn run(mut self) {
        let far_future = Instant::now() + Duration::from_secs(FAR_FUTURE_SECS);
        let reap_sleep = sleep_until(far_future);
        tokio::pin!(reap_sleep);

        loop {
            tokio::select! {
                maybe_cmd = self.rx.recv() => {
                    let Some(cmd) = maybe_cmd else {
                        if let Some(active_run) = &self.active_run {
                            active_run.abort_signal.set_ctrlc();
                        }
                        self.deregister();
                        break;
                    };
                    self.handle_command(cmd, &mut reap_sleep).await;
                }
                maybe_done = self.run_done_rx.recv() => {
                    let Some(done) = maybe_done else {
                        self.deregister();
                        break;
                    };
                    self.handle_run_done(done, &mut reap_sleep).await;
                }
                Some(done) = self.hitl_approval_done_rx.recv() => {
                    self.refresh_history_snapshot().await;
                    let _ = done.reply.send(done.result);
                }
                _ = &mut reap_sleep, if self.reap_deadline.is_some() => {
                    if self.reap_now() {
                        break;
                    }
                    if self.subscribers == 0 && !self.is_running() {
                        self.arm_reap(&mut reap_sleep);
                    } else {
                        self.cancel_reap(&mut reap_sleep);
                    }
                }
            }
        }
    }

    async fn answer_subscribe(
        &mut self,
        reply: tokio::sync::oneshot::Sender<SubscribeResult>,
        reap_sleep: &mut std::pin::Pin<&mut Sleep>,
    ) {
        self.subscribers += 1;
        self.cancel_reap(reap_sleep);
        // Subscribe before discovery. Mapped advisories retain their sequence
        // stamp so each writer can fence them against its delivered cut.
        let events = self.broadcast_tx.subscribe();
        self.refresh_history_snapshot().await;
        self.republish_pending_activation().await;
        let observer_error = Box::pin(self.follow_external_work(reap_sleep))
            .await
            .err()
            .map(|error| format!("Failed to follow session: {error:#}"));
        let mut subscription = self.subscription().await;
        subscription.observer_error = observer_error;
        subscription.events = events;
        let _ = reply.send(subscription);
    }

    // qual:allow(complexity, max_cyclomatic=14) reason: "Exhaustive actor command dispatch keeps reply ownership and state transitions in one place."
    // qual:allow(complexity, max_function_lines=63) reason: "Command variants dispatch to scoped handlers; Observe adds a payload-free reply without another actor task."
    async fn handle_command(
        &mut self,
        cmd: SessionCommand,
        reap_sleep: &mut std::pin::Pin<&mut Sleep>,
    ) {
        match cmd {
            SessionCommand::Subscribe { reply } => self.answer_subscribe(reply, reap_sleep).await,
            SessionCommand::Prompt {
                text,
                options,
                reply,
            } => {
                let result = self.handle_prompt(text, options, reap_sleep).await;
                let _ = reply.send(result);
            }
            SessionCommand::Cancel { reply } => self.answer_interrupt(reply).await,
            SessionCommand::Compact { reply } => self.answer_compact(reply).await,
            SessionCommand::HitlApprovalDecision {
                tool_call_id,
                approved,
                note,
                reply,
            } => self.answer_hitl_legacy(tool_call_id, approved, note, reply),
            SessionCommand::HitlApprovalDecisionExact {
                request,
                approved,
                note,
                reply,
            } => self.answer_hitl_exact(request, approved, note, reply),
            SessionCommand::InteractionResponse {
                interaction_id,
                request_seq,
                response,
                reply,
            } => self.answer_interaction(interaction_id, request_seq, response, reply),
            SessionCommand::SurfaceAction { submission, reply } => {
                self.answer_surface_action(submission, reply)
            }
            SessionCommand::Observe { reply } => {
                self.refresh_history_snapshot().await;
                let _ = reply.send(self.subscription().await);
            }
            SessionCommand::Get { reply } => {
                self.refresh_history_snapshot().await;
                let _ = reply.send(self.session_info().await);
            }
            SessionCommand::Unsubscribe => {
                self.subscribers = self.subscribers.saturating_sub(1);
                if self.subscribers == 0 && self.following_external && self.pending.is_empty() {
                    // Dropping observation never sets the worker's abort signal.
                    self.run_done_task = None;
                    self.active_run = None;
                    self.following_external = false;
                    self.refresh_history_snapshot().await;
                }
                if self.subscribers == 0 && !self.is_running() {
                    self.arm_reap(reap_sleep);
                }
            }
            #[cfg(test)]
            SessionCommand::EmitTestEvent { event } => {
                let _ = self.broadcast_tx.send(event);
            }
            #[cfg(test)]
            SessionCommand::Panic => panic!("test-triggered session actor panic"),
        }
    }

    async fn handle_prompt(
        &mut self,
        text: String,
        mut options: SessionPromptOptions,
        reap_sleep: &mut std::pin::Pin<&mut Sleep>,
    ) -> PromptResult {
        if self.actor_config.call_fn.is_none() {
            match self.admit_prompt(&text, &options).await {
                Ok(admitted) => {
                    options.admitted = Some(admitted);
                    if !options.attachment_refs.is_empty() {
                        self.broadcast_attachment_metadata().await;
                    }
                }
                Err(error) => {
                    return PromptResult::Rejected {
                        reason: format!("{error:#}"),
                    }
                }
            }
        }
        let message_id = options
            .admitted
            .as_ref()
            .map(|admitted| crate::ag_ui_sync::wire_message_id(admitted.user_msg_id()).to_string());
        let Some(active_run) = &self.active_run else {
            let run_id = self.start_run(text, options, reap_sleep).await;
            return PromptResult::Accepted {
                run_id: run_id.to_string(),
                message_id,
            };
        };

        // Test executors support same-turn injection. Real turns queue the
        // complete prompt for a fresh turn after completion.
        let run_id = active_run.run_id.clone();
        let injected = active_run
            .inject_tx
            .as_ref()
            .is_some_and(|tx| tx.try_send(text.clone()).is_ok());
        if !injected {
            self.pending.push_back(PendingPrompt { text, options });
        }
        PromptResult::Enqueued {
            run_id: run_id.to_string(),
            message_id,
        }
    }

    async fn broadcast_attachment_metadata(&mut self) {
        self.refresh_history_snapshot().await;
        if let Some(observer) = &self.observer {
            self.broadcast_tx
                .output(LocalEvent::Attachments(observer.clone()));
        }
    }

    async fn handle_run_done(
        &mut self,
        done: RunFinished,
        reap_sleep: &mut std::pin::Pin<&mut Sleep>,
    ) {
        if !self
            .active_run
            .as_ref()
            .is_some_and(|run| run.run_id == done.run_id)
        {
            return;
        }
        self.run_done_task = None;
        self.active_run = None;
        self.following_external = false;
        self.refresh_history_snapshot().await;
        self.broadcast_pending_interaction();
        match &done.result {
            Ok(harnx_runtime::LoopResult::Completed)
            | Ok(harnx_runtime::LoopResult::AwaitingHitlApproval { .. }) => {
                self.finish_completed_run(&done)
            }
            Ok(harnx_runtime::LoopResult::HandoffRequested {
                agent,
                session_id,
                prompt,
                tool_call_id,
            }) => match done
                .handoff
                .take(tool_call_id.as_deref(), agent, session_id.clone())
                .await
            {
                Ok(prepared) => {
                    // Identity lookup makes this dispatch future stack-heavy on Windows' 1 MiB default stack.
                    Box::pin(self.dispatch_handoff_to_target(
                        &done,
                        handoff::HandoffRequest {
                            prepared,
                            prompt: prompt.clone(),
                            handoff_tool_call_id: tool_call_id.clone(),
                        },
                    ))
                    .await;
                }
                Err(error) => self.fail_handoff(&done, error),
            },
            Err(err) => self.fail_run(&done, err),
        }
        self.replay_pending_or_arm_reap(reap_sleep).await;
    }

    /// A turn's follow or task failed: tell the clients still on the stream,
    /// and leave the state the latest durable read derived. This replica must
    /// report what a fresh replica would derive from the same log and lease,
    /// including a stalled turn nobody is running (issue #2625). The broadcast
    /// `RUN_ERROR` stays the live notice; `session/get` reports the durable
    /// answer.
    fn fail_run(&mut self, done: &RunFinished, err: &anyhow::Error) {
        let message = done
            .handoff
            .take_failure()
            .unwrap_or_else(|| format!("{err:#}"));
        log::error!(
            "session run failed: agent={} session_id={} run_id={}: {message}",
            self.key.display_ref(),
            self.key.session,
            done.run_id,
        );
        done.sink.sink.close_text_segment();
        let _ = self.broadcast_tx.send(Event::RunError(RunErrorEvent {
            base: base_event(),
            message,
            code: None,
        }));
    }

    fn finish_completed_run(&mut self, done: &RunFinished) {
        let result = match &self.state {
            SessionState::AwaitingApproval { pending } => Some(serde_json::json!({
                "outcome": pending.metadata.clone()
            })),
            SessionState::Idle
            | SessionState::Pending
            | SessionState::Stalled { .. }
            | SessionState::Running { .. }
            | SessionState::Interrupting
            | SessionState::Interrupted { .. } => None,
        };
        self.finish_run(done, result);
        if matches!(
            self.state,
            SessionState::Idle | SessionState::Stalled { .. } | SessionState::Running { .. }
        ) {
            self.state = SessionState::Idle;
        }
    }

    fn finish_run(&self, done: &RunFinished, result: Option<serde_json::Value>) {
        done.sink.sink.close_text_segment();
        if let Some(message) = done.sink.sink.take_run_error() {
            let _ = self.broadcast_tx.send(Event::RunError(RunErrorEvent {
                base: base_event(),
                message,
                code: None,
            }));
        } else {
            let _ = self.broadcast_tx.send(Event::RunFinished(RunFinishedEvent {
                base: base_event(),
                thread_id: done.thread_id.clone(),
                run_id: done.run_id.clone(),
                result,
            }));
        }
    }

    async fn replay_pending_or_arm_reap(&mut self, reap_sleep: &mut std::pin::Pin<&mut Sleep>) {
        // Replay after every terminal outcome, including errors, interrupts, and
        // handoffs. Explicit cancellation clears the queue before aborting.
        if let Some(pending) = self.pending.pop_front() {
            self.start_run(pending.text, pending.options, reap_sleep)
                .await;
        } else if self.subscribers == 0 {
            self.arm_reap(reap_sleep);
        }
    }

    fn broadcast_run_started(&self, run_id: &RunId, thread_id: &ThreadId) {
        let _ = self.broadcast_tx.send(Event::RunStarted(RunStartedEvent {
            base: base_event(),
            thread_id: thread_id.clone(),
            run_id: run_id.clone(),
        }));
    }

    fn run_event_sink(&self, prompt_config: &GlobalConfig) -> Arc<BroadcastEventSender> {
        let event_prompt_config = Arc::new(ConfigLock::new(prompt_config.read().clone()));
        Arc::new(BroadcastEventSender::new(
            self.broadcast_tx.clone(),
            MessageId::random(),
            Self::event_context(event_prompt_config),
        ))
    }

    // qual:allow(iosp) — A single actor-owned retry turn validates refreshed state before retiring or recovering external work.
    async fn follow_external_work(
        &mut self,
        reap_sleep: &mut std::pin::Pin<&mut Sleep>,
    ) -> anyhow::Result<()> {
        if self.key.cluster() != harnx_runtime::config::LOCAL_CLUSTER_KEY
            || self.actor_config.call_fn.is_some()
            || self.active_run.is_some()
            || matches!(
                self.state,
                SessionState::AwaitingApproval { .. } | SessionState::Interrupting
            )
        {
            return Ok(());
        }
        let Some(previous) = &self.observer else {
            return Ok(());
        };
        let Some(prompt_seq) = previous.pending_prompt_seq else {
            // A lease alone can belong to compaction or a settling worker. It
            // cannot supply the identity of an unresolved turn.
            return Ok(());
        };
        let Some(session) = self.control_session().await? else {
            return Ok(());
        };
        let Some(receipt) = session
            .observe_existing_prompt_pinned(previous.replay.cut(), prompt_seq)
            .await?
        else {
            self.refresh_history_snapshot().await;
            return Ok(());
        };
        // Hydrate exactly the subscriber cut, not an earlier actor discovery.
        let read = LocalObserver::load(
            &self.actor_config.base_config,
            &self.key,
            Some(receipt.initial_cut().upper_sequence()),
        )
        .await?;
        receipt.initial_cut().validate().await?;
        crate::ag_ui_local::same_incarnation(Some(previous), &read)?;
        self.worker_active = read.worker_active;
        self.history_warnings = read.warnings(self.key.session());
        self.observer = Some(Arc::new(read));
        self.start_run(
            String::new(),
            SessionPromptOptions {
                admitted: Some(crate::session_actor_types::PromptReceipt::Local(Box::new(
                    receipt,
                ))),
                ..Default::default()
            },
            reap_sleep,
        )
        .await;
        self.following_external = true;
        Ok(())
    }

    async fn start_run(
        &mut self,
        text: String,
        options: SessionPromptOptions,
        reap_sleep: &mut std::pin::Pin<&mut Sleep>,
    ) -> RunId {
        self.cancel_reap(reap_sleep);
        let prompt_config = self.prompt_config().await;
        if self.actor_config.call_fn.is_some() {
            self.admit_injected_run(&prompt_config, &options).await;
        }
        let limits = prompt_config.read().run_context.clone();
        let run_id = RunId::random();
        let thread_id = derive_thread_id(&self.key.session);
        let started_at = Utc::now();
        let abort_signal = create_abort_signal();
        let (inject_tx, inject_rx) = test_injection_channel(self.actor_config.call_fn.is_some());

        self.broadcast_run_started(&run_id, &thread_id);

        let done_tx = self.run_done_tx.clone();
        let run_id_for_task = run_id.clone();
        let thread_id_for_task = thread_id.clone();
        let sink = self.run_event_sink(&prompt_config);
        let sink_for_task = sink.clone();
        let attachment_refs = options.attachment_refs.clone();
        let handoff = handoff::HandoffPreparation::new(
            self.actor_config.base_config.clone(),
            self.registry.clone(),
        );
        let turn = ActorTurnParams {
            handoff: handoff.clone(),
            admitted: options.admitted,
            prompt_config,
            call_fn: self.actor_config.call_fn.clone(),
            abort_signal: abort_signal.clone(),
            inject_rx,
            working_dir: options.working_dir,
            event_tx: self.broadcast_tx.clone(),
            text,
            attachment_refs: attachment_refs.clone(),
            sink: sink_for_task.clone(),
            local_worker: self.actor_config.local_worker.clone(),
            key: self.key.clone(),
        };
        let task = AbortOnDropHandle::new(tokio::spawn(async move {
            let loop_result = run_actor_turn_supervised(turn).await;
            let _ = done_tx
                .send(RunFinished {
                    handoff,
                    limits,
                    run_id: run_id_for_task,
                    result: loop_result,
                    sink: sink_for_task,
                    thread_id: thread_id_for_task,
                    attachment_refs,
                })
                .await;
        }));

        self.run_done_task = Some(task);
        self.active_run = Some(ActiveRun {
            run_id: run_id.clone(),
            started_at,
            abort_signal,
            inject_tx,
        });
        self.state = SessionState::Running {
            run_id: run_id.to_string(),
            started_at,
        };
        run_id
    }

    async fn session_info(&self) -> SessionInfo {
        let mut warnings = self.history_warnings.clone();
        let snapshot = match &self.observer {
            Some(observer) => match observer.materialize().await {
                Ok(snapshot) => snapshot,
                Err(error) => {
                    warnings.push(format!("Failed to build session transcript: {error:#}"));
                    HistorySnapshot::default()
                }
            },
            None => self.injected_history_snapshot().await,
        };
        let last_turn = match &self.observer {
            Some(observer) => match observer.last_turn().await {
                Ok(last_turn) => last_turn,
                Err(error) => {
                    warnings.push(format!("Failed to read last turn: {error:#}"));
                    None
                }
            },
            None => None,
        };
        SessionInfo {
            state: self.state.clone(),
            worker_active: self.worker_active,
            history_snapshot: snapshot.messages,
            history_reasoning: snapshot.reasoning,
            compaction: snapshot.compaction,
            history_warnings: warnings,
            capabilities: SessionCapabilities {
                can_prompt: true,
                can_cancel: true,
                supports_snapshot: true,
            },
            last_turn,
        }
    }

    /// Whether this actor is doing work that must not be reaped out from under
    /// a client. An interrupted or interrupting session is not: its turn is
    /// over or unresolved, and the session log — not this actor — is the
    /// authority on which, so a replacement actor rebuilds the same answer.
    fn is_running(&self) -> bool {
        matches!(
            self.state,
            SessionState::Running { .. } | SessionState::AwaitingApproval { .. }
        )
    }

    /// The first-claim deadline a follower gives a durable prompt, from the
    /// same configured budget `session/get` uses to report it unclaimed.
    fn lease_acquisition_timeout(&self) -> Duration {
        Duration::from_secs(
            self.actor_config
                .base_config
                .data
                .nats_lease_acquisition_timeout_secs,
        )
    }

    /// Drop this actor's registry entry, leaving any replacement under the same key in place.
    fn deregister(&self) {
        self.registry
            .remove_if(&self.key, |_, handle| handle.actor_id == self.actor_id);
    }

    /// Whether this actor is done: its idle deadline has passed and it managed to deregister,
    /// which is the point of no return for a reap.
    fn reap_now(&self) -> bool {
        self.should_reap() && self.deregister_for_reap()
    }

    /// Deregister for reaping, but only if nobody outside the registry holds a handle.
    ///
    /// `strong_count == 1` means the registry's own sender is the last one, so no caller is
    /// mid-request. Any other count means a caller already cloned the handle and would hit a
    /// closed channel the moment this actor stops, which is exactly the spurious 503 the reap
    /// used to cause. DashMap holds the shard lock across both the check and the removal, and
    /// handing out a handle needs that same lock, so no caller can slip in between the two.
    fn deregister_for_reap(&self) -> bool {
        self.registry
            .remove_if(&self.key, |_, handle| {
                handle.actor_id == self.actor_id && handle.tx.strong_count() == 1
            })
            .is_some()
    }

    fn arm_reap(&mut self, reap_sleep: &mut std::pin::Pin<&mut Sleep>) {
        let deadline = Instant::now() + self.reap_ttl;
        self.reap_deadline = Some(deadline);
        reap_sleep.as_mut().reset(deadline);
    }

    fn cancel_reap(&mut self, reap_sleep: &mut std::pin::Pin<&mut Sleep>) {
        self.reap_deadline = None;
        reap_sleep
            .as_mut()
            .reset(Instant::now() + Duration::from_secs(FAR_FUTURE_SECS));
    }

    fn should_reap(&self) -> bool {
        self.reap_deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
            && self.subscribers == 0
            && !self.is_running()
            && self.rx.is_empty()
    }
}

struct BroadcastEventSender {
    sink: AgUiSink,
    tx: LocalEventSender,
}

#[derive(Clone)]
struct SessionEventContext {
    prompt_config: GlobalConfig,
}

impl SessionEventContext {
    fn new(prompt_config: GlobalConfig) -> Self {
        Self { prompt_config }
    }

    fn usage_context(&self) -> Option<crate::ag_ui::UsageContextSnapshot> {
        let config = self.prompt_config.read();
        let session = config.session.as_ref()?;
        Some(crate::ag_ui::UsageContextSnapshot::from_session(session))
    }
}

impl BroadcastEventSender {
    fn new(
        tx: LocalEventSender,
        message_id: MessageId,
        session_event_context: SessionEventContext,
    ) -> Self {
        let session_context = Arc::new(move || session_event_context.usage_context());
        let tx = tx.scoped();
        Self {
            sink: AgUiSink::new_local_with_context(tx.clone(), message_id, session_context),
            tx,
        }
    }
}

impl harnx_core::event::AgentEventSink for BroadcastEventSender {
    fn emit(&self, event: harnx_core::event::AgentEvent) {
        self.sink.emit(event);
    }
}

fn build_loop_ctx(
    handoff: handoff::HandoffPreparation,
    prompt_config: GlobalConfig,
    call_fn: Option<AgentCallFn>,
    abort_signal: AbortSignal,
    inject_rx: mpsc::Receiver<String>,
    working_dir: Option<std::path::PathBuf>,
    event_tx: LocalEventSender,
) -> AgentLoopContext {
    let shared_injected_text = Arc::new(Mutex::new(inject_rx));
    let on_tool_round: OnToolRoundFn = Arc::new(move |merged_input, _results: &[ToolResult]| {
        let shared_injected_text = shared_injected_text.clone();
        let event_tx = event_tx.clone();
        Box::pin(async move {
            let mut inject_rx = shared_injected_text.lock().await;
            if let Ok(text) = inject_rx.try_recv() {
                merged_input.set_injected_user_text(text.clone());
                let _ = event_tx.send(Event::Custom(ag_ui_core::event::CustomEvent {
                    base: base_event(),
                    name: "pending_message_consumed".to_string(),
                    value: serde_json::json!({ "text": text }),
                }));
            }
            Ok(())
        })
    });
    let mut ctx = harnx_session::build_context(
        prompt_config,
        call_fn,
        abort_signal,
        Some(on_tool_round),
        working_dir,
    );
    ctx.prepare_handoff_fn = Some(handoff.callback());
    ctx
}

async fn prompt_config_for_agent_session_from_global(
    base_config: &Config,
    key: &SessionKey,
    test_memory_log: bool,
) -> GlobalConfig {
    let agent_ref = key.display_ref();
    let (target, prompt_config) = crate::resolve_agent_target(base_config, &agent_ref)
        .await
        .expect("set actor agent");
    assert_eq!(
        &target,
        key.target(),
        "actor target must resolve consistently"
    );
    {
        let mut cfg = prompt_config.write();
        if test_memory_log {
            cfg.use_session(Some(&key.session))
                .expect("set actor session");
            if let Some(session) = cfg.session.as_mut() {
                let sink = test_log::test_session_log(key);
                let entries = sink.entries();
                let runtime = std::sync::Arc::new(
                    sink as std::sync::Arc<dyn config::session::SessionAppendSink>,
                );
                if !entries.is_empty() {
                    let raw = entries.into_iter().enumerate().collect::<Vec<_>>();
                    let mut replayed =
                        config::session::replay_log_entries_for_external(&raw, &key.session, false)
                            .expect("replay test session log");
                    replayed.model = session.model.clone();
                    replayed.model_id = session.model_id.clone();
                    replayed.agent_name = session.agent_name.clone();
                    replayed.agent_instructions = session.agent_instructions.clone();
                    replayed.id = key.session.clone();
                    replayed.session_id = Some(key.session.clone());
                    replayed.runtime = Some(runtime);
                    *session = replayed;
                } else {
                    session.runtime = Some(runtime);
                }
            }
        } else {
            let mut session =
                config::session::new(&cfg, &key.session, None).expect("create NATS actor session");
            session.id = key.session.clone();
            session.session_id = Some(key.session.clone());
            cfg.session = Some(session);
        }
    }
    prompt_config
}

fn build_input(
    prompt_config: &GlobalConfig,
    text: &str,
    attachment_refs: &[String],
) -> anyhow::Result<harnx_core::input::Input> {
    let mut input = config::input::from_str(prompt_config, text, None);
    input.set_attachment_refs(attachment_refs.to_vec());
    Ok(input)
}

fn base_event() -> BaseEvent {
    BaseEvent {
        timestamp: None,
        raw_event: None,
    }
}

// Loads the base test config directly from `$HARNX_CONFIG_DIR/config.yaml`.
//
// This deliberately does NOT touch the process-global current directory and
// does NOT acquire the sandbox env lock. `load_from_file` takes an explicit
// path, so there is no shared mutable state to guard, and acquiring the lock
// here would self-deadlock: callers routinely hold a live `TestConfigSandbox`
// (which owns the same env lock guard for its whole lifetime) while calling
// this function.
pub(crate) fn load_base_config_for_tests() -> Config {
    let root = std::env::var_os("HARNX_CONFIG_DIR").expect("HARNX_CONFIG_DIR set");
    let config_file = std::path::PathBuf::from(&root).join("config.yaml");
    Config::load_from_file(&config_file).expect("load config")
}

async fn open_frontend_session(
    config: NatsSessionConfig,
    global: &GlobalConfig,
    abort: AbortSignal,
) -> anyhow::Result<NatsSession> {
    if config.cluster == harnx_runtime::config::LOCAL_CLUSTER_KEY {
        Box::pin(NatsSession::from_global_config_observed(
            config, global, abort,
        ))
        .await
    } else {
        NatsSession::from_global_config(config, global, abort).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{wait_for_state, TestConfigSandbox};
    use anyhow::anyhow;
    use harnx_core::{
        event::{AgentEvent, ContentBlock, ModelEvent},
        message::{Message, MessageContent, MessageRole},
        tool::ToolCall,
    };
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::{
        sync::{oneshot, Notify},
        time::sleep,
    };

    fn key(agent: &str, session: &str) -> SessionKey {
        SessionKey::local(agent.to_string(), session.to_string())
    }

    async fn subscribe(handle: &SessionHandle) -> SubscribeResult {
        let (reply_tx, reply_rx) = oneshot::channel();
        handle
            .tx
            .send(SessionCommand::Subscribe { reply: reply_tx })
            .await
            .expect("send subscribe");
        reply_rx.await.expect("recv subscribe reply")
    }

    async fn get_info(handle: &SessionHandle) -> SessionInfo {
        let (reply_tx, reply_rx) = oneshot::channel();
        handle
            .tx
            .send(SessionCommand::Get { reply: reply_tx })
            .await
            .expect("send get");
        reply_rx.await.expect("recv get reply")
    }

    async fn prompt(handle: &SessionHandle, text: &str) -> PromptResult {
        prompt_with_options(handle, text, SessionPromptOptions::default()).await
    }

    async fn prompt_with_options(
        handle: &SessionHandle,
        text: &str,
        options: SessionPromptOptions,
    ) -> PromptResult {
        let (reply_tx, reply_rx) = oneshot::channel();
        handle
            .tx
            .send(SessionCommand::Prompt {
                text: text.to_string(),
                options,
                reply: reply_tx,
            })
            .await
            .expect("send prompt");
        reply_rx.await.expect("recv prompt reply")
    }

    async fn cancel(handle: &SessionHandle) {
        let (reply_tx, reply_rx) = oneshot::channel();
        handle
            .tx
            .send(SessionCommand::Cancel { reply: reply_tx })
            .await
            .expect("send cancel");
        reply_rx
            .await
            .expect("recv cancel reply")
            .expect("cancellation accepted");
    }

    fn registry_with_call_fn(call_fn: AgentCallFn) -> SessionRegistry {
        SessionRegistry::new_for_tests(
            load_base_config_for_tests(),
            Duration::from_millis(50),
            Some(call_fn),
        )
    }

    #[tokio::test]
    async fn hitl_approval_routing_survives_cancel_command() {
        harnx_core::require_nextest();
        let sandbox = TestConfigSandbox::new();
        sandbox.write_agent("plain", "You are plain.");
        let config = load_base_config_for_tests();
        // Without canonical metadata, routing returns false before acquiring the worker lock.
        // Seed a completed log too: Cancel requires an existing stream and the actor stays idle.
        if !crate::test_support::seed_nats_session(
            &config,
            crate::test_support::NatsSessionSeed {
                agent: "plain",
                session_id: "approval-mailbox",
                messages: &[Message::new(
                    MessageRole::Assistant,
                    MessageContent::Text("Ready for approval routing.".to_string()),
                )],
            },
        )
        .await
        {
            return;
        }
        let registry = SessionRegistry::new_for_tests(config, Duration::from_millis(50), None);
        let local_worker = registry.local_worker_for_tests();
        let handle = registry.get_or_spawn(key("plain", "approval-mailbox"));
        // Establish the broker-backed actor before measuring lock independence;
        // cold broker startup is not part of the cancellation latency contract.
        wait_for_state(&handle, "ready for approval routing", |state| {
            matches!(state, SessionState::Idle)
        })
        .await;
        let worker_guard = local_worker.lock().await;
        let (approval_reply_tx, mut approval_reply_rx) = oneshot::channel();
        handle
            .tx
            .send(SessionCommand::HitlApprovalDecision {
                tool_call_id: "approval-call".to_string(),
                approved: true,
                note: None,
                reply: approval_reply_tx,
            })
            .await
            .expect("send approval decision");

        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut approval_reply_rx)
                .await
                .is_err(),
            "routing should still be waiting for the worker lock"
        );
        // Two fresh NATS connections and platform setup can exceed 1s under loaded CI;
        // keep the guard held so a worker-lock deadlock still hits this bounded timeout.
        tokio::time::timeout(Duration::from_secs(10), cancel(&handle))
            .await
            .expect("Cancel must remain responsive while approval routing is in flight");

        drop(worker_guard);
        let result = tokio::time::timeout(Duration::from_secs(10), approval_reply_rx)
            .await
            .expect("approval routing must complete after Cancel")
            .expect("Cancel must not drop the approval reply")
            .expect("approval routing succeeds");
        assert!(!result, "the session has no pending approval to apply");
    }
    fn load_session_messages(agent: &str, session_id: &str) -> Vec<Message> {
        super::load_test_session_messages(agent, session_id)
    }

    async fn wait_for_session_messages(
        agent: &str,
        session_id: &str,
        predicate: impl Fn(&[Message]) -> bool,
    ) -> Vec<Message> {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let messages = load_session_messages(agent, session_id);
                if predicate(&messages) {
                    return messages;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for persisted session {agent}/{session_id}"))
    }

    async fn assert_persisted_user_message(agent: &str, session_id: &str, expected: &str) {
        let messages = wait_for_session_messages(agent, session_id, |messages| {
            messages
                .iter()
                .any(|msg| msg.role.is_user() && msg.content.to_text() == expected)
        })
        .await;
        let user_texts: Vec<String> = messages
            .iter()
            .filter(|msg| msg.role.is_user())
            .map(|msg| msg.content.to_text())
            .collect();
        assert!(user_texts.iter().any(|text| text == expected));
    }

    #[tokio::test]
    async fn session_actor_idle_prompt_runs_and_broadcasts_lifecycle() {
        let _guard = harnx_runtime::client::TestStateGuard::new(None).await;
        let sandbox = TestConfigSandbox::new();
        sandbox.write_agent("plain", "You are plain.");

        let call_fn: AgentCallFn = Arc::new(|_input, _config, _abort| {
            Box::pin(async {
                Ok((
                    "assistant1".to_string(),
                    None,
                    vec![],
                    harnx_runtime::client::CompletionTokenUsage::default(),
                ))
            })
        });
        let registry = registry_with_call_fn(call_fn);
        let handle = registry.get_or_spawn(key("plain", "idle-prompt"));
        let mut sub = subscribe(&handle).await.events;

        let result = prompt(&handle, "hello actor").await;
        let run_id = match result {
            PromptResult::Accepted { run_id, .. } => run_id,
            other => panic!("expected Accepted, got {other:?}"),
        };

        let mut saw_started = false;
        let mut saw_finished = false;
        for _ in 0..4 {
            match sub.recv().await.expect("recv event") {
                Event::RunStarted(event) => {
                    assert_eq!(event.run_id.to_string(), run_id);
                    saw_started = true;
                }
                Event::RunFinished(event) => {
                    assert_eq!(event.run_id.to_string(), run_id);
                    saw_finished = true;
                    break;
                }
                _ => {}
            }
        }
        assert!(saw_started);
        assert!(saw_finished);
    }

    #[tokio::test]
    async fn session_actor_prompt_run_text_events_reach_subscriber() {
        let _guard = harnx_runtime::client::TestStateGuard::new(None).await;
        let sandbox = TestConfigSandbox::new();
        sandbox.write_agent("plain", "You are plain.");

        let call_fn: AgentCallFn = Arc::new(move |_input, _config, _abort| {
            Box::pin(async move {
                harnx_core::sink::emit_agent_event(harnx_core::event::AgentEvent::Model(
                    harnx_core::event::ModelEvent::MessageChunk {
                        blocks: vec![harnx_core::event::ContentBlock::Text(
                            "hello subscriber".to_string(),
                        )],
                    },
                ));
                Ok((
                    "done".to_string(),
                    None,
                    vec![],
                    harnx_runtime::client::CompletionTokenUsage::default(),
                ))
            })
        });
        let registry = registry_with_call_fn(call_fn);
        let handle = registry.get_or_spawn(key("plain", "subscriber-text"));
        let mut sub = subscribe(&handle).await;

        let accepted = prompt(&handle, "emit text").await;
        let run_id = match accepted {
            PromptResult::Accepted { run_id, .. } => run_id,
            other => panic!("expected Accepted, got {other:?}"),
        };

        let mut saw_text = false;
        let mut saw_finished = false;
        for _ in 0..16 {
            let event = tokio::time::timeout(Duration::from_secs(2), sub.events.recv())
                .await
                .expect("recv timeout")
                .expect("event recv");
            match event {
                Event::TextMessageContent(content) => {
                    if content.delta.contains("hello subscriber") {
                        saw_text = true;
                    }
                }
                Event::RunFinished(finished) if finished.run_id.to_string() == run_id => {
                    saw_finished = true;
                    break;
                }
                Event::RunFinished(_) => {}
                _ => {}
            }
        }

        assert!(
            saw_text,
            "expected text content event on subscriber broadcast receiver"
        );
        assert!(saw_finished, "expected run finished event for prompted run");
    }

    #[tokio::test]
    async fn session_actor_running_prompt_injects_mid_loop() {
        let _guard = harnx_runtime::client::TestStateGuard::new(None).await;
        let sandbox = TestConfigSandbox::new();
        sandbox.write_agent("plain", "You are plain.");

        let first_tool_round_started = Arc::new(Notify::new());
        let release_first_tool_round = Arc::new(Notify::new());
        let second_call_release = Arc::new(Notify::new());
        let call_count = Arc::new(AtomicUsize::new(0));
        let call_fn: AgentCallFn = {
            let first_tool_round_started = first_tool_round_started.clone();
            let release_first_tool_round = release_first_tool_round.clone();
            let second_call_release = second_call_release.clone();
            let call_count = call_count.clone();
            Arc::new(move |input, _config, _abort| {
                let first_tool_round_started = first_tool_round_started.clone();
                let release_first_tool_round = release_first_tool_round.clone();
                let second_call_release = second_call_release.clone();
                let injected = input.injected_user_text.clone();
                let n = call_count.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move {
                    if n == 0 {
                        first_tool_round_started.notify_one();
                        release_first_tool_round.notified().await;
                        Ok((
                            "tool round".to_string(),
                            None,
                            vec![ToolCall::new(
                                "noop".to_string(),
                                json!({}),
                                Some("inject-call".to_string()),
                                None,
                            )],
                            harnx_runtime::client::CompletionTokenUsage::default(),
                        ))
                    } else if n == 1 {
                        second_call_release.notified().await;
                        assert_eq!(injected.as_deref(), Some("queued follow-up"));
                        Ok((
                            "done after inject".to_string(),
                            None,
                            vec![],
                            harnx_runtime::client::CompletionTokenUsage::default(),
                        ))
                    } else {
                        Ok((
                            "done".to_string(),
                            None,
                            vec![],
                            harnx_runtime::client::CompletionTokenUsage::default(),
                        ))
                    }
                })
            })
        };
        let registry = registry_with_call_fn(call_fn);
        let handle = registry.get_or_spawn(key("plain", "inject"));
        let _sub = subscribe(&handle).await;

        let _ = prompt(&handle, "initial user request").await;
        first_tool_round_started.notified().await;
        let enqueued = prompt(&handle, "queued follow-up").await;
        assert!(matches!(enqueued, PromptResult::Enqueued { .. }));

        let mut events = subscribe(&handle).await.events;
        let event_watcher = tokio::spawn(async move {
            while let Ok(event) = events.recv().await {
                if let Event::Custom(custom) = event {
                    if custom.name == "pending_message_consumed"
                        && custom.value.get("text").and_then(|v| v.as_str())
                            == Some("queued follow-up")
                    {
                        return true;
                    }
                }
            }
            false
        });

        release_first_tool_round.notify_one();
        tokio::task::yield_now().await;
        second_call_release.notify_one();

        assert!(tokio::time::timeout(Duration::from_secs(5), event_watcher)
            .await
            .expect("timed out waiting for pending message event")
            .expect("watcher task panicked"));

        assert_persisted_user_message("plain", "inject", "queued follow-up").await;
    }

    struct FifoInjectionHarness {
        first_tool_round_started: Arc<Notify>,
        release_first_tool_round: Arc<Notify>,
        second_tool_round_started: Arc<Notify>,
        release_second_tool_round: Arc<Notify>,
        third_tool_round_started: Arc<Notify>,
        release_third_tool_round: Arc<Notify>,
        seen_injected: Arc<tokio::sync::Mutex<Vec<Option<String>>>>,
        call_count: Arc<AtomicUsize>,
    }

    impl FifoInjectionHarness {
        fn new() -> Self {
            Self {
                first_tool_round_started: Arc::new(Notify::new()),
                release_first_tool_round: Arc::new(Notify::new()),
                second_tool_round_started: Arc::new(Notify::new()),
                release_second_tool_round: Arc::new(Notify::new()),
                third_tool_round_started: Arc::new(Notify::new()),
                release_third_tool_round: Arc::new(Notify::new()),
                seen_injected: Arc::new(tokio::sync::Mutex::new(Vec::new())),
                call_count: Arc::new(AtomicUsize::new(0)),
            }
        }

        fn build_call_fn(&self) -> AgentCallFn {
            let first_tool_round_started = self.first_tool_round_started.clone();
            let release_first_tool_round = self.release_first_tool_round.clone();
            let second_tool_round_started = self.second_tool_round_started.clone();
            let release_second_tool_round = self.release_second_tool_round.clone();
            let third_tool_round_started = self.third_tool_round_started.clone();
            let release_third_tool_round = self.release_third_tool_round.clone();
            let seen_injected = self.seen_injected.clone();
            let call_count = self.call_count.clone();
            Arc::new(move |input, _config, _abort| {
                let first_tool_round_started = first_tool_round_started.clone();
                let release_first_tool_round = release_first_tool_round.clone();
                let second_tool_round_started = second_tool_round_started.clone();
                let release_second_tool_round = release_second_tool_round.clone();
                let third_tool_round_started = third_tool_round_started.clone();
                let release_third_tool_round = release_third_tool_round.clone();
                let seen_injected = seen_injected.clone();
                let call_count = call_count.clone();
                let injected = input.injected_user_text.clone();
                Box::pin(async move {
                    let n = call_count.fetch_add(1, Ordering::SeqCst);
                    seen_injected.lock().await.push(injected.clone());
                    match n {
                        0 => {
                            first_tool_round_started.notify_one();
                            release_first_tool_round.notified().await;
                            Ok((
                                "tool round one".to_string(),
                                None,
                                vec![ToolCall::new(
                                    "noop".to_string(),
                                    json!({}),
                                    Some("call-1".to_string()),
                                    None,
                                )],
                                harnx_runtime::client::CompletionTokenUsage::default(),
                            ))
                        }
                        1 => {
                            second_tool_round_started.notify_one();
                            release_second_tool_round.notified().await;
                            assert_eq!(injected.as_deref(), Some("second"));
                            Ok((
                                "tool round two".to_string(),
                                None,
                                vec![ToolCall::new(
                                    "noop".to_string(),
                                    json!({}),
                                    Some("call-2".to_string()),
                                    None,
                                )],
                                harnx_runtime::client::CompletionTokenUsage::default(),
                            ))
                        }
                        2 => {
                            third_tool_round_started.notify_one();
                            release_third_tool_round.notified().await;
                            assert_eq!(injected.as_deref(), Some("third"));
                            Ok((
                                "done after third".to_string(),
                                None,
                                vec![],
                                harnx_runtime::client::CompletionTokenUsage::default(),
                            ))
                        }
                        other => panic!("unexpected tool round {other}"),
                    }
                })
            })
        }

        async fn drive_injections(&self, handle: &SessionHandle) {
            let accepted = prompt(handle, "initial user request").await;
            assert!(matches!(accepted, PromptResult::Accepted { .. }));
            self.first_tool_round_started.notified().await;

            let second_prompt = prompt(handle, "second").await;
            assert!(matches!(second_prompt, PromptResult::Enqueued { .. }));
            let third_prompt = prompt(handle, "third").await;
            assert!(matches!(third_prompt, PromptResult::Enqueued { .. }));

            self.release_first_tool_round.notify_one();
            self.second_tool_round_started.notified().await;
            self.release_second_tool_round.notify_one();
            self.third_tool_round_started.notified().await;
            self.release_third_tool_round.notify_one();
            wait_for_state(handle, "idle", |state| *state == SessionState::Idle).await;
        }
    }

    fn assert_fifo_persisted_messages(agent: &str, session_id: &str) {
        let all_persisted = load_session_messages(agent, session_id);
        assert!(
            all_persisted.iter().any(|msg| {
                msg.role.is_user()
                    && harnx_core::timing_identity::is_timing_notice(&msg.content.to_text())
            }),
            "timing notice should be persisted in session log"
        );
        let user_texts: Vec<String> = all_persisted
            .iter()
            .filter(|msg| {
                msg.role.is_user()
                    && !harnx_core::timing_identity::is_timing_notice(&msg.content.to_text())
            })
            .map(|msg| msg.content.to_text())
            .collect();
        assert_eq!(
            user_texts,
            vec![
                "initial user request".to_string(),
                "second".to_string(),
                "third".to_string()
            ]
        );
    }

    #[tokio::test]
    async fn session_actor_running_prompt_preserves_multiple_mid_loop_injections_fifo() {
        let _guard = harnx_runtime::client::TestStateGuard::new(None).await;
        let sandbox = TestConfigSandbox::new();
        sandbox.write_agent("plain", "You are plain.");

        let harness = FifoInjectionHarness::new();
        let registry = registry_with_call_fn(harness.build_call_fn());
        let handle = registry.get_or_spawn(key("plain", "inject-fifo"));
        let _sub = subscribe(&handle).await;

        harness.drive_injections(&handle).await;

        let seen_injected = harness.seen_injected.lock().await.clone();
        assert_eq!(
            seen_injected,
            vec![None, Some("second".to_string()), Some("third".to_string())]
        );
        assert_fifo_persisted_messages("plain", "inject-fifo");
    }

    #[tokio::test]
    async fn session_actor_model_tool_call_executes_and_persists_results() {
        let _guard = harnx_runtime::client::TestStateGuard::new(None).await;
        let sandbox = TestConfigSandbox::new();
        sandbox.write_agent_with_front_matter(
            "plain",
            "model: openai:gpt-4o\nuse_tools: harnx_agent_session_history_read",
            "You are plain.",
        );

        let call_count = Arc::new(AtomicUsize::new(0));
        let seen_tool_results = Arc::new(tokio::sync::Mutex::new(Vec::<String>::new()));
        let call_fn: AgentCallFn = {
            let call_count = Arc::clone(&call_count);
            let seen_tool_results = Arc::clone(&seen_tool_results);
            Arc::new(move |input, _config, _abort| {
                let call_count = Arc::clone(&call_count);
                let seen_tool_results = Arc::clone(&seen_tool_results);
                let tool_results = input
                    .tool_calls()
                    .as_ref()
                    .map(|calls| calls.tool_results.clone())
                    .unwrap_or_default();
                Box::pin(async move {
                    let round = call_count.fetch_add(1, Ordering::SeqCst);
                    match round {
                        0 => Ok((
                            "searching history".to_string(),
                            None,
                            vec![ToolCall::new(
                                "harnx_agent_session_history_read".to_string(),
                                json!({"types": ["message"], "limit": 5}),
                                Some("history-1".to_string()),
                                None,
                            )],
                            harnx_runtime::client::CompletionTokenUsage::default(),
                        )),
                        1 => {
                            let outputs = tool_results
                                .iter()
                                .map(|result| result.output.to_string())
                                .collect::<Vec<_>>();
                            *seen_tool_results.lock().await = outputs.clone();
                            assert_eq!(tool_results.len(), 1, "expected merged tool result");
                            assert_eq!(
                                tool_results[0].call.name,
                                "harnx_agent_session_history_read"
                            );
                            assert!(
                                outputs[0].contains(r#"\"events\":[]"#),
                                "new NATS session history should initially be empty: {}",
                                outputs[0]
                            );
                            Ok((
                                "history checked".to_string(),
                                None,
                                vec![],
                                harnx_runtime::client::CompletionTokenUsage::default(),
                            ))
                        }
                        other => panic!("unexpected llm round {other}"),
                    }
                })
            })
        };

        let registry = registry_with_call_fn(call_fn);
        let handle = registry.get_or_spawn(key("plain", "tool-history"));
        let mut sub = subscribe(&handle).await.events;

        let result = prompt(&handle, "hello actor").await;
        let run_id = match result {
            PromptResult::Accepted { run_id, .. } => run_id,
            other => panic!("expected Accepted, got {other:?}"),
        };

        loop {
            match sub.recv().await.expect("recv event") {
                Event::RunFinished(finished) if finished.run_id.to_string() == run_id => break,
                Event::RunFinished(_) => {}
                _ => {}
            }
        }

        assert_eq!(
            call_count.load(Ordering::SeqCst),
            2,
            "tool result must trigger follow-up LLM round"
        );
        let seen_tool_results = seen_tool_results.lock().await.clone();
        assert_eq!(
            seen_tool_results.len(),
            1,
            "expected one executed tool result"
        );
    }

    #[tokio::test]
    async fn session_actor_cancel_persists_and_returns_idle() {
        let _guard = harnx_runtime::client::TestStateGuard::new(None).await;
        let sandbox = TestConfigSandbox::new();
        sandbox.write_agent("plain", "You are plain.");

        let gate_ready = Arc::new(Notify::new());
        let gate_release = Arc::new(Notify::new());
        let call_fn: AgentCallFn = {
            let gate_ready = gate_ready.clone();
            let gate_release = gate_release.clone();
            Arc::new(move |_input, _config, _abort| {
                let gate_ready = gate_ready.clone();
                let gate_release = gate_release.clone();
                Box::pin(async move {
                    gate_ready.notify_one();
                    gate_release.notified().await;
                    Ok((
                        "tool before cancel".to_string(),
                        None,
                        vec![ToolCall::new(
                            "noop".to_string(),
                            json!({}),
                            Some("cancel-call".to_string()),
                            None,
                        )],
                        harnx_runtime::client::CompletionTokenUsage::default(),
                    ))
                })
            })
        };
        let registry = registry_with_call_fn(call_fn);
        let handle = registry.get_or_spawn(key("plain", "cancel"));
        let _sub = subscribe(&handle).await;

        let _ = prompt(&handle, "cancel me").await;
        gate_ready.notified().await;
        let info = get_info(&handle).await;
        assert!(matches!(info.state, SessionState::Running { .. }));
        cancel(&handle).await;
        gate_release.notify_one();

        let info = wait_for_state(&handle, "idle after cancellation", |state| {
            *state == SessionState::Idle
        })
        .await;
        assert_eq!(info.state, SessionState::Idle);

        let persisted = load_session_messages("plain", "cancel");
        let user_texts: Vec<String> = persisted
            .iter()
            .filter(|msg| msg.role.is_user())
            .map(|msg| msg.content.to_text())
            .collect();
        assert!(user_texts.iter().any(|text| text == "cancel me"));
    }

    #[tokio::test]
    async fn session_actor_finish_boundary_prompt_is_not_lost() {
        let _guard = harnx_runtime::client::TestStateGuard::new(None).await;
        let sandbox = TestConfigSandbox::new();
        sandbox.write_agent("plain", "You are plain.");

        let second_turn_started = Arc::new(Notify::new());
        let call_count = Arc::new(AtomicUsize::new(0));
        let call_fn: AgentCallFn = {
            let second_turn_started = second_turn_started.clone();
            let call_count = call_count.clone();
            Arc::new(move |input, _config, _abort| {
                let second_turn_started = second_turn_started.clone();
                let text = input.text();
                let n = call_count.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move {
                    if n == 0 {
                        Ok((
                            "first response".to_string(),
                            None,
                            vec![],
                            harnx_runtime::client::CompletionTokenUsage::default(),
                        ))
                    } else {
                        second_turn_started.notify_one();
                        assert_eq!(text, "boundary prompt");
                        Ok((
                            "second response".to_string(),
                            None,
                            vec![],
                            harnx_runtime::client::CompletionTokenUsage::default(),
                        ))
                    }
                })
            })
        };
        let registry = registry_with_call_fn(call_fn);
        let handle = registry.get_or_spawn(key("plain", "boundary"));
        let _sub = subscribe(&handle).await;

        let _ = prompt(&handle, "first prompt").await;
        sleep(Duration::from_millis(5)).await;
        let enqueued = prompt(&handle, "boundary prompt").await;
        assert!(matches!(
            enqueued,
            PromptResult::Enqueued { .. } | PromptResult::Accepted { .. }
        ));
        second_turn_started.notified().await;
        wait_for_state(&handle, "idle after boundary prompt", |state| {
            *state == SessionState::Idle
        })
        .await;

        let user_texts: Vec<String> = load_session_messages("plain", "boundary")
            .iter()
            .filter(|msg| msg.role.is_user())
            .map(|msg| msg.content.to_text())
            .collect();
        assert!(user_texts.iter().any(|text| text == "boundary prompt"));
        assert!(call_count.load(Ordering::SeqCst) >= 2);
    }

    #[tokio::test]
    async fn session_actor_error_closes_text_segment_before_run_error() {
        let _guard = harnx_runtime::client::TestStateGuard::new(None).await;
        let sandbox = TestConfigSandbox::new();
        sandbox.write_agent("plain", "You are plain.");

        let call_fn: AgentCallFn = Arc::new(move |_input, _config, _abort| {
            Box::pin(async move {
                harnx_core::sink::emit_agent_event(AgentEvent::Model(ModelEvent::MessageChunk {
                    blocks: vec![ContentBlock::Text("partial text".to_string())],
                }));
                Err(anyhow!("plain failure after text"))
            })
        });

        let registry = registry_with_call_fn(call_fn);
        let handle = registry.get_or_spawn(key("plain", "error-close-text"));
        let mut sub = subscribe(&handle).await.events;

        let run_id = match prompt(&handle, "error after text").await {
            PromptResult::Accepted { run_id, .. } => run_id,
            other => panic!("expected Accepted, got {other:?}"),
        };

        let mut event_types = Vec::new();
        tokio::time::timeout(Duration::from_secs(10), async {
            while let Ok(event) = sub.recv().await {
                let event_type = match &event {
                    Event::RunStarted(started) if started.run_id.to_string() == run_id => {
                        Some("RUN_STARTED")
                    }
                    Event::TextMessageContent(_) => Some("TEXT_MESSAGE_CONTENT"),
                    Event::TextMessageEnd(_) => Some("TEXT_MESSAGE_END"),
                    Event::RunError(_) => Some("RUN_ERROR"),
                    _ => None,
                };
                if let Some(event_type) = event_type {
                    event_types.push(event_type);
                    if event_type == "RUN_ERROR" {
                        break;
                    }
                }
            }
        })
        .await
        .expect("timed out waiting for run error");

        let text_end_index = event_types
            .iter()
            .position(|event| *event == "TEXT_MESSAGE_END")
            .expect("expected text segment end before run error");
        let run_error_index = event_types
            .iter()
            .position(|event| *event == "RUN_ERROR")
            .expect("expected run error event");
        assert!(
            text_end_index < run_error_index,
            "TEXT_MESSAGE_END must precede RUN_ERROR: {event_types:?}"
        );
    }

    #[tokio::test]
    async fn session_actor_get_reports_running_then_idle() {
        let _guard = harnx_runtime::client::TestStateGuard::new(None).await;
        let sandbox = TestConfigSandbox::new();
        sandbox.write_agent("plain", "You are plain.");

        let gate_ready = Arc::new(Notify::new());
        let gate_release = Arc::new(Notify::new());
        let call_fn: AgentCallFn = {
            let gate_ready = gate_ready.clone();
            let gate_release = gate_release.clone();
            Arc::new(move |_input, _config, _abort| {
                let gate_ready = gate_ready.clone();
                let gate_release = gate_release.clone();
                Box::pin(async move {
                    gate_ready.notify_one();
                    gate_release.notified().await;
                    Ok((
                        "done".to_string(),
                        None,
                        vec![],
                        harnx_runtime::client::CompletionTokenUsage::default(),
                    ))
                })
            })
        };
        let registry = registry_with_call_fn(call_fn);
        let handle = registry.get_or_spawn(key("plain", "state"));
        let _sub = subscribe(&handle).await;

        let result = prompt(&handle, "state prompt").await;
        let run_id = match result {
            PromptResult::Accepted { run_id, .. } => run_id,
            other => panic!("expected Accepted, got {other:?}"),
        };
        gate_ready.notified().await;

        let running = get_info(&handle).await;
        match running.state {
            SessionState::Running {
                run_id: active_run_id,
                ..
            } => assert_eq!(active_run_id, run_id),
            other => panic!("expected Running state, got {other:?}"),
        }

        gate_release.notify_one();

        let idle = wait_for_state(&handle, "idle", |state| *state == SessionState::Idle).await;
        assert_eq!(idle.state, SessionState::Idle);
    }

    fn handoff_dispatch_call_fn(
        source_count: Arc<AtomicUsize>,
        target_count: Arc<AtomicUsize>,
    ) -> AgentCallFn {
        let source_count_clone = source_count;
        let target_count_clone = target_count;

        // Stateful call_fn: source returns handoff tool call, target returns text
        Arc::new(move |_input, config, _abort| {
            let source_count = source_count_clone.clone();
            let target_count = target_count_clone.clone();
            let agent_name = config
                .read()
                .agent
                .as_ref()
                .map(|a| a.name().to_string())
                .unwrap_or_default();
            Box::pin(async move {
                if agent_name == "source-agent" {
                    source_count.fetch_add(1, Ordering::SeqCst);
                    // Return a handoff tool call - triggers HandoffRequested
                    Ok((
                        "handoff now".to_string(),
                        None,
                        vec![ToolCall::new(
                            "target-agent_session_handoff".to_string(),
                            json!({ "prompt": "delegated work" }),
                            Some("handoff-call-1".to_string()),
                            None,
                        )],
                        harnx_runtime::client::CompletionTokenUsage::default(),
                    ))
                } else if agent_name == "target-agent" {
                    target_count.fetch_add(1, Ordering::SeqCst);
                    // Target completes normally
                    Ok((
                        "target-response".to_string(),
                        None,
                        vec![],
                        harnx_runtime::client::CompletionTokenUsage::default(),
                    ))
                } else {
                    panic!("unexpected agent: {}", agent_name);
                }
            })
        })
    }

    async fn wait_for_handoff_finish(
        source_sub: &mut crate::local_events::LocalEventReceiver,
        source_run_id: &str,
    ) -> String {
        let mut handoff_session_id = None;

        // Wait for source run to finish (RUN_FINISHED) and observe handoff event
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match source_sub.recv().await.expect("recv event") {
                    Event::RunFinished(finished) => {
                        if finished.run_id.to_string() == source_run_id {
                            // Source run completed
                            break;
                        }
                    }
                    Event::Custom(event) if event.name == "session_handoff" => {
                        assert_eq!(event.value["agent"].as_str(), Some("target-agent"));
                        handoff_session_id = event.value["session_id"].as_str().map(str::to_string);
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for source run to finish");

        handoff_session_id.expect("session_handoff event should be emitted")
    }

    fn assert_persisted_handoff_result(handoff_session_id: &str) {
        let entries = test_log::test_session_log(&key("source-agent", "source-session")).entries();
        let result = entries
            .iter()
            .find_map(|entry| match entry {
                harnx_core::session::SessionLogEntry::ToolResults { results, .. } => results
                    .iter()
                    .find(|result| result.id.as_deref() == Some("handoff-call-1")),
                _ => None,
            })
            .expect("persisted handoff tool result");
        assert_eq!(
            result.output["handoff"],
            json!({
                "agent": "target-agent", "session_id": handoff_session_id,
            })
        );
        assert_eq!(result.output["session_id"], handoff_session_id);
        assert!(result.output["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains(handoff_session_id));
    }

    #[tokio::test]
    async fn session_actor_handoff_dispatches_to_target_actor() {
        // Exercise real handoff tool detection and dispatch into the target actor.
        let _guard = harnx_runtime::client::TestStateGuard::new(None).await;
        let sandbox = TestConfigSandbox::new();

        // Write source agent WITH handoff tool enabled - required for handoff detection
        sandbox.write_agent_with_front_matter(
            "source-agent",
            "model: openai:gpt-4o\nuse_tools: target-agent_session_handoff",
            "You are the source agent.",
        );
        sandbox.write_agent("target-agent", "You are the target agent.");
        if !crate::test_support::ensure_test_nats().await {
            return;
        }

        let source_count = Arc::new(AtomicUsize::new(0));
        let target_count = Arc::new(AtomicUsize::new(0));
        let call_fn = handoff_dispatch_call_fn(source_count.clone(), target_count.clone());

        let registry = registry_with_call_fn(call_fn);
        let source_handle = registry.get_or_spawn(key("source-agent", "source-session"));
        let mut source_sub = subscribe(&source_handle).await.events;

        // Prompt the source agent
        let result = prompt(&source_handle, "start handoff").await;
        let source_run_id = match result {
            PromptResult::Accepted { run_id, .. } => run_id,
            other => panic!("expected Accepted, got {other:?}"),
        };

        let handoff_session_id = wait_for_handoff_finish(&mut source_sub, &source_run_id).await;

        // Verify source call_fn was invoked exactly once
        assert_eq!(
            source_count.load(Ordering::SeqCst),
            1,
            "source agent should be invoked once"
        );

        assert_eq!(handoff_session_id.len(), 6);
        assert!(
            harnx_runtime::utils::session_name::decode_timestamp_session_id(&handoff_session_id)
                .is_some(),
            "handoff without an explicit session ID should reserve a short ID"
        );

        assert_persisted_handoff_result(&handoff_session_id);

        assert_persisted_user_message("target-agent", &handoff_session_id, "delegated work").await;
        assert_eq!(
            target_count.load(Ordering::SeqCst),
            1,
            "target agent should be invoked once by handoff dispatch"
        );

        // Verify the target actor was registered (created by handoff)
        assert!(
            registry.has_session(&key("target-agent", &handoff_session_id)),
            "target session should be registered in registry after handoff dispatch"
        );
    }

    #[path = "session_actor_panic_abort_tests.rs"]
    mod panic_abort_tests;

    #[path = "session_actor_registry_tests.rs"]
    mod registry_tests;

    // NATS-backed serve tests spawn a local worker subprocess via
    // `LocalWorkerSupervisor` (Unix process-group management), so they are
    // Unix-only. Gated to avoid unused-import/dead-code errors on Windows.
    #[cfg(unix)]
    #[path = "session_actor_nats_tests.rs"]
    mod nats_tests;

    #[path = "worker_startup_tests.rs"]
    mod worker_startup_tests;

    mod pending_tests;

    mod timeout_tests;
}
