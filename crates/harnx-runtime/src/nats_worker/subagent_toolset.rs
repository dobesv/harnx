//! NATS toolset for nested sub-agent sessions.

#[cfg(test)]
mod experiment_inheritance_tests;

mod completed_output;
mod response_fit;
mod termination;

// Child-session metadata admission: the strict `metadata` argument, the
// durable replay gate and the first-writer checkpoint guards shared by the
// sync and async paths.
pub(super) mod child_metadata;

// Child-session metadata: end-to-end new/prompt coverage against a real
// worker.
#[cfg(test)]
mod child_metadata_prompt_tests;

// Broker-backed coverage for the metadata argument across new/prompt/send.
#[cfg(test)]
mod child_metadata_tests;

// Durable async dispatch (session_send) and prompt-specific bounded
// observation (session_wait), plus the shared bounded read contract used by
// both wait and session_load.
pub(crate) mod async_session;

// Also the reader behind the session-history built-in, which reads the
// active session's own log under the same contract.
pub(crate) mod session_read;

#[cfg(test)]
mod interrupt_tests;

#[cfg(test)]
mod policy_tests;
#[cfg(test)]
mod tool_server_strict_tests;

#[cfg(test)]
#[path = "subagent_toolset/session_load_tests.rs"]
mod session_load_tests;

// Broker-backed coverage for session_load's current-metadata reads (plan
// #2970 T3): the safe projection, variable previews, missing-vs-broker
// distinction, prompt-scoped current state and child-edit/replay survival.
#[cfg(test)]
#[path = "subagent_toolset/session_load_metadata_tests.rs"]
mod session_load_metadata_tests;

// Broker-backed coverage for session_load's budget contract (plan #2970 T3):
// optional metadata/progress can neither stall nor overflow a page in either
// cursor mode, pending identity survives, and transcript paging is
// identical with and without variable previews.
#[cfg(test)]
#[path = "subagent_toolset/session_load_budget_tests.rs"]
mod session_load_budget_tests;

#[cfg(test)]
#[path = "subagent_toolset/session_async_wiring_tests.rs"]
mod session_async_wiring_tests;

use super::subagent_progress::{ReportedInvocation, SubagentProgressReporter};
use crate::nats_event_sink::NatsEventSink;
use crate::nats_session::{NatsSession, NatsSessionConfig, NatsTurnResult};
use crate::nats_session_log::NatsSessionLog;
use crate::nats_worker::SessionActivationRoute;
use crate::SynthesizedResult;
use async_nats::jetstream;
use async_trait::async_trait;
use harnx_blob_store::media::{get_media, optional_attachments_bucket};
use harnx_core::cid_url::CidUrl;
use harnx_core::event::SubAgentProgress;
use harnx_core::message::{ImageUrl, MessageContent, MessageContentPart};
use harnx_core::package_namespace::sanitize_for_tool_name;
use harnx_core::session::SessionLogEntry;
use harnx_toolset::{
    ToolInvocation, ToolInvocationContext, ToolInvokeError, ToolProgressKind, ToolSpec, Toolset,
    SUBAGENT_SESSION_CANCEL_TOOL, SUBAGENT_SESSION_LOAD_TOOL, SUBAGENT_SESSION_NEW_TOOL,
    SUBAGENT_SESSION_PROMPT_TOOL, SUBAGENT_SESSION_SEND_TOOL, SUBAGENT_SESSION_WAIT_TOOL,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::HashSet, time::Duration};
use tokio_util::sync::CancellationToken;

// `_session_new` takes no prompt content — only the optional metadata
// update — so a fixed bootstrap message creates the durable session and
// preserves blocking call-and-return semantics.
const SESSION_NEW_INITIAL_PROMPT: &str = "Start a new session.";
const SUBAGENT_PROGRESS_HEARTBEAT: Duration = Duration::from_secs(10);
/// How often a dispatched prompt's progress watcher re-reads the child's
/// durable log for terminal evidence. The heartbeat stays the cadence for
/// liveness/title updates; this bounds how late a terminal row can arrive
/// after the child settles.
const SUBAGENT_PROGRESS_POLL: Duration = Duration::from_secs(2);

#[derive(Clone)]
pub(crate) struct SubagentSessionRoute {
    cluster: String,
    activation: SessionActivationRoute,
}

impl SubagentSessionRoute {
    pub(crate) fn new(cluster: impl Into<String>, activation: SessionActivationRoute) -> Self {
        Self {
            cluster: cluster.into(),
            activation,
        }
    }

    pub(crate) fn cluster(&self) -> &str {
        &self.cluster
    }

    pub(crate) fn activation_route(&self) -> &SessionActivationRoute {
        &self.activation
    }

    fn session_config(&self, agent: &str, session_id: Option<String>) -> NatsSessionConfig {
        NatsSessionConfig {
            cluster: self.cluster.clone(),
            initializer: crate::SessionInitializer::named(
                agent,
                harnx_core::agent_config::AgentVariables::default(),
            ),
            session_id,
            activation_route: self.activation.clone(),
        }
    }
}

/// Four-tool NATS adapter for one configured agent.
// qual:allow(srp, god_struct) reason: "SubagentToolset is the single NATS adapter facade for the subagent session tools: every method shares the same connections, metadata store and routing state (LCOM4=1), and splitting it would scatter one adapter's wiring across modules."
pub(crate) struct SubagentToolset {
    agent: String,
    route: SubagentSessionRoute,
    server_name: String,
    client: async_nats::Client,
    jetstream: jetstream::Context,
    session_metadata: crate::nats_session_metadata::SessionMetadataStore,
    replicas: usize,
    progress_heartbeat: Duration,
    progress_poll: Duration,
    /// Per-pass I/O bound of dispatched-prompt watchers' durable scan. `None`
    /// keeps the observation default (`IO_LIMIT`); tests pin a smaller bound
    /// to span several passes in milliseconds. See `WatchScan::refresh`.
    watcher_pass_limit: Option<Duration>,
    lease_acquisition_timeout: Duration,
    run_policy: Option<TargetRunPolicy>,
    default_user_id: Option<String>,
}

pub(crate) struct SubagentNats {
    client: async_nats::Client,
    jetstream: jetstream::Context,
    session_metadata: crate::nats_session_metadata::SessionMetadataStore,
    replicas: usize,
    lease_acquisition_timeout: Duration,
}

impl SubagentNats {
    pub(crate) fn new(
        client: async_nats::Client,
        jetstream: jetstream::Context,
        session_metadata: crate::nats_session_metadata::SessionMetadataStore,
        replicas: usize,
    ) -> Self {
        Self {
            client,
            jetstream,
            session_metadata,
            replicas,
            lease_acquisition_timeout: crate::nats_session::LEASE_ACQUISITION_TIMEOUT,
        }
    }

    pub(crate) fn with_lease_acquisition_timeout(mut self, timeout: Duration) -> Self {
        self.lease_acquisition_timeout = timeout;
        self
    }
}

struct ProgressReporterStart {
    child_session_id: String,
    parent_session_id: Option<String>,
    invocation_id: String,
    tool_call_id: Option<String>,
}

impl SubagentToolset {
    pub(crate) fn new(
        agent: impl Into<String>,
        route: SubagentSessionRoute,
        nats: SubagentNats,
    ) -> Self {
        let agent = agent.into();
        Self {
            server_name: subagent_server_name(&agent),
            agent,
            route,
            client: nats.client,
            jetstream: nats.jetstream,
            session_metadata: nats.session_metadata,
            replicas: nats.replicas,
            progress_heartbeat: SUBAGENT_PROGRESS_HEARTBEAT,
            progress_poll: SUBAGENT_PROGRESS_POLL,
            watcher_pass_limit: None,
            lease_acquisition_timeout: nats.lease_acquisition_timeout,
            run_policy: None,
            default_user_id: None,
        }
    }

    pub(crate) fn with_run_policy(mut self, policy: TargetRunPolicy) -> Self {
        self.run_policy = Some(policy);
        self
    }

    pub(crate) fn with_default_user_id(mut self, user_id: Option<String>) -> Self {
        self.default_user_id = user_id;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_progress_heartbeat(mut self, heartbeat: Duration) -> Self {
        self.progress_heartbeat = heartbeat;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_progress_poll(mut self, poll: Duration) -> Self {
        self.progress_poll = poll;
        self
    }

    /// Pin the dispatched-prompt watcher's per-pass durable-scan bound. A
    /// bind-time budget bug would starve the watcher after this bound, so a
    /// small value reproduces long-running children without a real sleep.
    #[cfg(test)]
    pub(crate) fn with_watcher_pass_limit(mut self, limit: Duration) -> Self {
        self.watcher_pass_limit = Some(limit);
        self
    }

    /// Test-facing wrapper; production paths use the claim-bearing variant.
    #[cfg(test)]
    async fn create_session(
        &self,
        session_id: Option<String>,
        parent_session_id: Option<&str>,
        tool_call_id: Option<&str>,
    ) -> Result<NatsSession, ToolInvokeError> {
        let session_id = match session_id {
            Some(id) => id,
            None => {
                self.reserve_child_session_id(
                    parent_session_id,
                    tool_call_id,
                    None,
                    &uuid::Uuid::now_v7().to_string(),
                    chrono::Utc::now().timestamp_millis() as u64,
                )
                .await?
            }
        };
        Ok(self
            .create_session_with_claim(Some(session_id), parent_session_id, tool_call_id, None)
            .await?
            .0)
    }

    /// The claim-bearing create: a patch-bearing creation both carries the
    /// requested state in the first canonical record and verifies the real
    /// Created/Existing outcome, so a competing creator can never be
    /// silently mutated or dispatched against.
    async fn create_session_with_claim(
        &self,
        session_id: Option<String>,
        parent_session_id: Option<&str>,
        tool_call_id: Option<&str>,
        creation: Option<&child_metadata::ChildCreation>,
    ) -> Result<(NatsSession, crate::nats_session::SessionMetadataClaim), ToolInvokeError> {
        if session_id.is_none() {
            return Err(ToolInvokeError::Fatal(
                "child session ID must be reserved before open".into(),
            ));
        }
        let config = self
            .session_config(session_id, parent_session_id, tool_call_id)
            .await?;
        let (session, claim) = NatsSession::new_with_resolved_options_initializer(
            config,
            crate::nats_session::NatsSessionConnections {
                replicas: self.replicas,
                client: self.client.clone(),
                jetstream: self.jetstream.clone(),
                abort_signal: harnx_core::abort::create_abort_signal(),
                lease_acquisition_timeout: self.lease_acquisition_timeout,
            },
            |initializer| async move {
                self.prepare_child_initializer(initializer, parent_session_id, false, creation)
                    .await
                    .map_err(|error| anyhow::anyhow!(error.to_string()))
            },
            |claim, session_id| {
                if let Some(creation) = creation {
                    child_metadata::verify_creation_claim(claim, &creation.invocation, session_id)?;
                }
                Ok(())
            },
        )
        .await
        .map_err(|error| {
            ToolInvokeError::Recoverable(format!("create sub-agent session: {error:#}"))
        })?;
        Ok((session, claim))
    }

    /// `tool_call_id` is the id the PARENT's transcript gave this call, not
    /// the wire id dispatch minted for it. The ancestor check looks the link
    /// up in the parent's `ToolCalls` entries, which only ever carry the
    /// transcript id, so a wire id there could never match and would leave
    /// every child reading as "parent still waiting". A call with no
    /// transcript id at all cannot be found in the parent's log either, so it
    /// gets no link rather than one that can only answer wrongly.
    async fn session_config(
        &self,
        session_id: Option<String>,
        parent_session_id: Option<&str>,
        tool_call_id: Option<&str>,
    ) -> Result<crate::NatsSessionConfig, ToolInvokeError> {
        let mut config = self.route.session_config(&self.agent, session_id.clone());
        if let (Some(parent_session_id), Some(tool_call_id)) = (parent_session_id, tool_call_id) {
            config.initializer.parent = Some(crate::nats_session_metadata::ParentLink {
                session_id: parent_session_id.to_string(),
                tool_call_id: tool_call_id.to_string(),
            });
        }

        config.initializer = config
            .initializer
            .with_default_user_id(self.default_user_id.clone());
        Ok(config)
    }

    /// Called only inside canonical creation/reservation boundaries. One
    /// parent snapshot supplies all inheritance; patches retain final precedence.
    /// Explicit IDs inherit only cohort, not ordinary properties/tool context.
    async fn prepare_child_initializer(
        &self,
        mut initializer: crate::SessionInitializer,
        parent_session_id: Option<&str>,
        generated: bool,
        creation: Option<&child_metadata::ChildCreation>,
    ) -> Result<crate::SessionInitializer, ToolInvokeError> {
        use crate::nats_session_metadata::{experiment_state, ExperimentState};
        let mut state = ExperimentState::None;
        if let Some(parent_id) = parent_session_id {
            let parent = self
                .session_metadata
                .get(parent_id)
                .await
                .map_err(|error| {
                    ToolInvokeError::Recoverable(format!("load parent session metadata: {error:#}"))
                })?;
            if let Some(parent) = parent {
                state = match experiment_state(&parent.metadata).map_err(|error| {
                    ToolInvokeError::Recoverable(format!("load parent experiment state: {error:#}"))
                })? {
                    Some(assigned @ ExperimentState::Assigned { .. }) => assigned,
                    _ => ExperimentState::None,
                };
                if generated {
                    initializer = inherit_from_parent(initializer, &parent.metadata)?;
                }
            }
        }
        initializer = initializer
            .with_default_user_id(self.default_user_id.clone())
            .with_experiment_state(state)
            .map_err(|error| ToolInvokeError::Recoverable(error.to_string()))?;
        if let Some(creation) = creation {
            crate::nats_session_metadata::apply_to_initializer(&mut initializer, &creation.patch)
                .map_err(|error| {
                ToolInvokeError::Recoverable(format!("invalid child creation metadata: {error:#}"))
            })?;
            initializer = initializer.with_creation_invocation(creation.invocation.clone());
        }
        Ok(initializer)
    }

    async fn reserve_child_session_id(
        &self,
        parent: Option<&str>,
        tool_call_id: Option<&str>,
        creation: Option<&child_metadata::ChildCreation>,
        invocation: &str,
        started_at_ms: u64,
    ) -> Result<String, ToolInvokeError> {
        let config = self.session_config(None, parent, tool_call_id).await?;
        crate::utils::session_name::reserve_invocation_session_id_with_initializer(
            &self.session_metadata,
            &config.initializer,
            invocation,
            started_at_ms,
            |initializer| async move {
                self.prepare_child_initializer(initializer, parent, true, creation)
                    .await
                    .map_err(|error| anyhow::anyhow!(error.to_string()))
            },
        )
        .await
        .map_err(|error| {
            ToolInvokeError::Recoverable(format!("reserve child admission: {error:#}"))
        })
    }

    async fn run_prompt(
        &self,
        params: termination::PromptParams,
    ) -> Result<CompletedSubagentTurn, ToolInvokeError> {
        Box::pin(termination::run_prompt(self, params)).await
    }
    async fn compose_prompt_content(
        &self,
        mut message: String,
        attachments: Vec<String>,
    ) -> Result<MessageContent, ToolInvokeError> {
        let attachments = parse_attachment_urls(attachments)?;
        let needs_media = attachments
            .iter()
            .any(|(_, url)| matches!(url, CidUrl::Media { .. }));
        let store = if needs_media {
            optional_attachments_bucket(&self.jetstream)
                .await
                .map_err(attachment_store_error)?
        } else {
            None
        };
        let mut images = Vec::new();
        for (raw, url) in attachments {
            if matches!(url, CidUrl::Plan { .. }) {
                append_attachment_line(&mut message, &url);
                continue;
            }
            let store = store.as_ref().ok_or_else(|| attachment_not_found(&raw))?;
            let Some((_, mime_type)) = get_media(store, &url)
                .await
                .map_err(attachment_store_error)?
            else {
                return Err(attachment_not_found(&raw));
            };
            if is_image_mime(&mime_type) {
                images.push(MessageContentPart::ImageUrl {
                    image_url: ImageUrl {
                        url: url.to_string(),
                    },
                });
            } else {
                append_attachment_line(&mut message, &url);
            }
        }
        if images.is_empty() {
            return Ok(MessageContent::Text(message));
        }
        let mut parts = vec![MessageContentPart::Text { text: message }];
        parts.extend(images);
        Ok(MessageContent::Array(parts))
    }

    async fn start_progress_reporter(
        &self,
        start: ProgressReporterStart,
    ) -> SubagentProgressReporter {
        let parent_sink = match start.parent_session_id {
            Some(parent_session_id) => Some(
                NatsEventSink::new(
                    self.client.clone(),
                    self.jetstream.clone(),
                    parent_session_id,
                )
                .await,
            ),
            None => None,
        };
        SubagentProgressReporter::start(
            ReportedInvocation {
                agent: self.agent.clone(),
                session_id: start.child_session_id,
                invocation_id: start.invocation_id,
                tool_call_id: start.tool_call_id,
            },
            parent_sink,
            self.session_metadata.clone(),
            self.progress_heartbeat,
        )
        .await
    }

    async fn turn_has_cancel(&self, result: &NatsTurnResult) -> bool {
        NatsSessionLog::new(
            self.jetstream.clone(),
            harnx_core::session_identity::session_key(Some(&self.agent), &result.session_id),
        )
        .load_events_async()
        .await
        .is_ok_and(|events| {
            let end = crate::nats_session::invocation_terminal_seq(&events, result.user_msg_seq)
                .unwrap_or(u64::MAX);
            events.iter().any(|(seq, entry)| {
                *seq > result.user_msg_seq
                    && *seq <= end
                    && matches!(entry, SessionLogEntry::Cancel { .. })
            })
        })
    }

    async fn session_new(
        &self,
        args: Value,
        cancel: CancellationToken,
        context: ToolInvocationContext,
    ) -> Result<Value, ToolInvokeError> {
        let args: NewSessionArgs = parse_args(SUBAGENT_SESSION_NEW_TOOL, args)?;
        let parent = checked_parent_scope(&context, args.parent_session_id.as_deref())?;
        // A patch-bearing create has no replay target to check before this
        // point; the durable plan inside `run_prompt` owns the guard. The
        // empty patch behaves exactly like an absent one.
        let metadata = child_metadata::extract(args.metadata)?
            .map(termination::PromptMetadata::Apply)
            .unwrap_or(termination::PromptMetadata::None);
        let result = self
            .run_prompt(termination::PromptParams {
                content: MessageContent::Text(SESSION_NEW_INITIAL_PROMPT.to_string()),
                session_id: None,
                parent_session_id: parent,
                tool_call_id: args.tool_call_id,
                timeout_secs: None,
                cancel,
                context,
                metadata,
            })
            .await?;
        self.turn_result_value(&result)
    }

    async fn session_prompt(
        &self,
        args: Value,
        cancel: CancellationToken,
        context: ToolInvocationContext,
    ) -> Result<Value, ToolInvokeError> {
        let args = parse_prompt_args(args)?;
        let parent = checked_parent_scope(&context, args.parent_session_id.as_deref())?;
        if args.message.trim().is_empty() {
            return Err(ToolInvokeError::Recoverable(
                "message must not be empty".to_string(),
            ));
        }
        let patch = child_metadata::extract(args.metadata)?;
        // Admission proof comes before fresh attachment composition: an
        // admitted replay must survive its original attachments having
        // disappeared, and must not reapply its patch over later child
        // edits. The saved checkpoint names the durable first-writer
        // target, so it takes precedence over the request's session_id —
        // the same order `run_prompt`'s checkpointed session uses.
        let target = child_metadata::checkpoint_session_id(&context)
            .or_else(|| normalize_session_id(args.session_id.clone()));
        let replay = match (&patch, &target) {
            (Some(_), Some(session_id)) => {
                let storage =
                    harnx_core::session_identity::session_key(Some(&self.agent), session_id);
                child_metadata::sync_replay_check(self, &storage, &context.call_id).await?
            }
            _ => child_metadata::ReplayCheck::Fresh,
        };
        let content = if replay.skips_fresh_compose() {
            // Durable content covers delivery; the fresh composition (which
            // re-fetches attachments) must not gate the replay.
            MessageContent::Text(args.message.clone())
        } else {
            self.compose_prompt_content(args.message.clone(), args.attachments.unwrap_or_default())
                .await?
        };
        let metadata = match patch {
            None => termination::PromptMetadata::None,
            Some(_) if replay.admitted() => termination::PromptMetadata::Admitted,
            Some(patch) => termination::PromptMetadata::Apply(patch),
        };
        let result = self
            .run_prompt(termination::PromptParams {
                content,
                session_id: normalize_session_id(args.session_id),
                parent_session_id: parent,
                tool_call_id: args.tool_call_id,
                timeout_secs: args.timeout_secs,
                cancel,
                context,
                metadata,
            })
            .await?;
        self.turn_result_value(&result)
    }

    fn turn_result_value(
        &self,
        completed: &CompletedSubagentTurn,
    ) -> Result<Value, ToolInvokeError> {
        termination::result_value(self, completed)
    }

    async fn session_load(&self, args: Value) -> Result<Value, ToolInvokeError> {
        let args: LoadArgs = parse_args(SUBAGENT_SESSION_LOAD_TOOL, args)?;
        let session_id = required_session_id(args.session_id)?;
        let mut read = args
            .read
            .unwrap_or_default()
            .resolve()
            .map_err(ToolInvokeError::Recoverable)?;
        let storage = harnx_core::session_identity::session_key(Some(&self.agent), &session_id);
        // Prompt scope is a pure read: it validates the target binding and
        // bounds the page to that prompt's turn. Load never resumes,
        // activates, repairs or waits on the session — and current metadata
        // is disclosed only after this namespace/binding validation.
        let mut status = None;
        let mut pending = None;
        if let Some(prompt_id) = args.prompt_id.as_deref() {
            if prompt_id.trim().is_empty() {
                return Err(ToolInvokeError::Recoverable(
                    "prompt_id must not be empty".into(),
                ));
            }
            let scope = self
                .prompt_load_scope(&storage, &session_id, prompt_id)
                .await?;
            session_read::scope_read_to_prompt(&mut read, scope.start, scope.end)
                .map_err(ToolInvokeError::Recoverable)?;
            status = Some(scope.status);
            pending = scope.pending_interaction;
        }
        // Current canonical metadata: an authoritative missing record reads
        // as `metadata: null`; a broker failure is an error, never a missing
        // record. The read is pure — no creation, activation or mutation.
        let record = self
            .session_metadata
            .get_for_agent(&session_id, &self.agent)
            .await
            .map_err(|error| {
                ToolInvokeError::Recoverable(format!("session metadata unavailable: {error:#}"))
            })?;
        let metadata = child_metadata::load_metadata(
            record.as_ref().map(|record| &record.metadata),
            args.include_variables,
            child_metadata::metadata_allowance(read.max_output_bytes),
        )?;
        let log = crate::nats_session_log::NatsSessionLog::new(self.jetstream.clone(), &storage);
        let scope = child_metadata::LoadScope {
            session_id,
            prompt_id: args.prompt_id.clone(),
            status,
            pending,
        };
        child_metadata::compose_load_page(&log, &read, &scope, &metadata).await
    }

    async fn prompt_load_scope(
        &self,
        storage: &str,
        session_id: &str,
        prompt_id: &str,
    ) -> Result<async_session::observation::PromptScope, ToolInvokeError> {
        async_session::observation::resolve_prompt_scope(self, storage, session_id, prompt_id)
            .await
            .map_err(|error| {
                ToolInvokeError::Recoverable(match error {
                    async_session::observation::PromptScopeError::UnknownPrompt => format!(
                        "prompt_id '{prompt_id}' is not a dispatched prompt of this session"
                    ),
                    async_session::observation::PromptScopeError::Evidence(evidence) => {
                        format!("prompt_id '{prompt_id}' binding cannot be proven: {evidence}")
                    }
                    async_session::observation::PromptScopeError::Unavailable => {
                        "session log unavailable for prompt-scoped load".to_string()
                    }
                })
            })
    }

    async fn session_cancel(
        &self,
        args: Value,
        context: ToolInvocationContext,
    ) -> Result<Value, ToolInvokeError> {
        let args: SessionArgs = parse_args(SUBAGENT_SESSION_CANCEL_TOOL, args)?;
        let session_id = required_session_id(args.session_id)?;
        let storage = harnx_core::session_identity::session_key(Some(&self.agent), &session_id);
        let log = crate::nats_session_log::NatsSessionLog::new(self.jetstream.clone(), &storage);
        let entries = log
            .load_events_async()
            .await
            .map_err(|error| ToolInvokeError::Recoverable(error.to_string()))?;
        let checkpoint = match context.checkpoint.clone() {
            Some(saved) => saved,
            None => {
                let current = self
                    .session_metadata
                    .active_admission(&storage, &entries)
                    .await
                    .map_err(|error| ToolInvokeError::Recoverable(error.to_string()))?;
                let proposed = json!({ "target_invocation": current.as_ref().map(|admission| admission.invocation_id.as_str()) });
                match context.checkpoint_store.as_ref() {
                    Some(store) => store
                        .checkpoint(proposed)
                        .await
                        .map_err(|error| ToolInvokeError::Recoverable(error.to_string()))?,
                    None => proposed,
                }
            }
        };
        let prompt_seq = match checkpoint["target_invocation"].as_str() {
            Some(id) => self
                .session_metadata
                .invocation_prompt_seq(&storage, id, &entries)
                .await
                .map_err(|error| ToolInvokeError::Recoverable(error.to_string()))?,
            None => None,
        };
        let Some(prompt_seq) = prompt_seq else {
            return Ok(json!({"outcome": "idle", "session_id": session_id}));
        };
        let request = crate::nats_session::interrupt::InterruptRequest {
            session_id: harnx_core::session_identity::session_key(Some(&self.agent), &session_id),
            cluster: self.route.cluster().to_string(),
            replicas: self.replicas,
            cancellation_id: format!("tool-stop:{}", context.call_id),
            requested_by: "session_cancel".to_string(),
            reason: "cancelled via session_cancel tool".into(),
        };
        let outcome = crate::nats_session::interrupt::interrupt_invocation(
            &self.jetstream,
            &self.client,
            self.route.activation_route(),
            request,
            prompt_seq,
        )
        .await
        .map_err(|error| {
            ToolInvokeError::Recoverable(format!(
                "cancel sub-agent session '{session_id}': {error:#}"
            ))
        })?;
        let mut value = serde_json::to_value(outcome)
            .map_err(|error| ToolInvokeError::Fatal(error.to_string()))?;
        value["session_id"] = json!(session_id);
        Ok(value)
    }
}

fn parse_attachment_urls(
    attachments: Vec<String>,
) -> Result<Vec<(String, CidUrl)>, ToolInvokeError> {
    let mut seen = HashSet::new();
    let mut parsed = Vec::with_capacity(attachments.len());
    for raw in attachments {
        let url = CidUrl::parse(&raw).map_err(|error| {
            ToolInvokeError::Recoverable(format!("invalid attachment URL '{raw}': {error}"))
        })?;
        if seen.insert(raw.clone()) {
            parsed.push((raw, url));
        }
    }
    Ok(parsed)
}

fn append_attachment_line(message: &mut String, url: &CidUrl) {
    message.push_str("\nAttachment: ");
    message.push_str(&url.to_string());
}

fn is_image_mime(mime_type: &str) -> bool {
    mime_type
        .split(';')
        .next()
        .is_some_and(|base| base.trim().to_ascii_lowercase().starts_with("image/"))
}

fn attachment_store_error(error: anyhow::Error) -> ToolInvokeError {
    ToolInvokeError::Recoverable(format!("inspect attachment: {error:#}"))
}

fn attachment_not_found(url: &str) -> ToolInvokeError {
    ToolInvokeError::Recoverable(format!("attachment not found: {url}"))
}

struct CompletedSubagentTurn {
    session_id: String,
    result: Option<NatsTurnResult>,
    progress: SubAgentProgress,
    termination: Option<SynthesizedResult>,
}

fn subagent_turn_failed(result: &NatsTurnResult, cancelled: bool) -> bool {
    if cancelled {
        return true;
    }
    if result.error.is_some() {
        return true;
    }
    result.response.is_none()
}

fn require_response(result: &NatsTurnResult) -> Result<&str, ToolInvokeError> {
    if let Some(error) = &result.error {
        return Err(ToolInvokeError::Recoverable(
            termination::subagent_error_message(
                format_args!("sub-agent turn failed: {error}"),
                &result.session_id,
            ),
        ));
    }
    result.response.as_deref().ok_or_else(|| {
        ToolInvokeError::Recoverable(termination::subagent_error_message(
            "sub-agent turn returned no final response",
            &result.session_id,
        ))
    })
}

/// Start a child with its parent's complete tool context and the properties
/// the parent marked inherit. Properties are descriptive, so a parent whose
/// properties can't be decoded still delegates; the child just starts
/// without them.
fn inherit_from_parent(
    initializer: crate::SessionInitializer,
    parent: &crate::nats_session_metadata::SessionMetadata,
) -> Result<crate::SessionInitializer, ToolInvokeError> {
    let tool_context = crate::nats_session_metadata::tool_context(parent).map_err(|error| {
        ToolInvokeError::Recoverable(format!("load parent session tool context: {error:#}"))
    })?;
    let properties = crate::nats_session_metadata::session_properties(parent)
        .map(|properties| properties.inherited())
        .unwrap_or_else(|error| {
            log::warn!(
                "sub-agent session starts without inherited properties: parent={} error={error:#}",
                parent.session_id
            );
            Default::default()
        });
    Ok(initializer
        .with_tool_context(tool_context)
        .with_properties(properties))
}

/// Cohort and lineage source comes only from authenticated invocation context.
fn optional_trusted_parent_scope(
    context: &ToolInvocationContext,
) -> Result<Option<String>, ToolInvokeError> {
    let from_identity = context.invoking_session.as_ref().map(|session| {
        harnx_core::session_identity::session_key(session.agent.as_deref(), &session.session_id)
    });
    let from_transport = context
        .invoking_session_id
        .as_ref()
        .filter(|key| !key.trim().is_empty());
    if let (Some(identity), Some(transport)) = (&from_identity, from_transport) {
        if identity != transport {
            return Err(ToolInvokeError::Fatal(
                "trusted parent session identity disagrees with storage scope".into(),
            ));
        }
    }
    Ok(from_identity
        .or_else(|| from_transport.cloned())
        .filter(|key| !key.trim().is_empty()))
}

fn checked_parent_scope(
    context: &ToolInvocationContext,
    supplied: Option<&str>,
) -> Result<Option<String>, ToolInvokeError> {
    let trusted = optional_trusted_parent_scope(context)?;
    if supplied.is_some_and(|supplied| Some(supplied) != trusted.as_deref()) {
        return Err(ToolInvokeError::Recoverable(
            "parent session argument disagrees with trusted storage scope".into(),
        ));
    }
    Ok(trusted)
}

fn normalize_invocation_parent(invocation: &mut ToolInvocation) -> Result<(), ToolInvokeError> {
    if matches!(
        invocation.tool.as_str(),
        SUBAGENT_SESSION_NEW_TOOL
            | SUBAGENT_SESSION_PROMPT_TOOL
            | SUBAGENT_SESSION_SEND_TOOL
            | SUBAGENT_SESSION_WAIT_TOOL
    ) {
        if invocation.tool != SUBAGENT_SESSION_WAIT_TOOL {
            // Validate the original input before transport normalization can
            // erase a conflicting hidden parent on this public route.
            checked_parent_scope(
                &invocation.context,
                invocation
                    .args
                    .get("__harnx_parent_session_id")
                    .and_then(Value::as_str),
            )?;
        }
        // A blank transport scope means "absent"; inserting it would make the
        // handler's own parent check reject the trusted parent.
        if let (Some(parent), Some(object)) = (
            invocation
                .context
                .invoking_session_id
                .clone()
                .filter(|parent| !parent.trim().is_empty()),
            invocation.args.as_object_mut(),
        ) {
            object.insert(
                "__harnx_parent_session_id".to_string(),
                Value::String(parent),
            );
        }
    }
    Ok(())
}

fn normalize_session_id(session_id: Option<String>) -> Option<String> {
    session_id.filter(|session_id| !session_id.trim().is_empty())
}

fn required_session_id(session_id: String) -> Result<String, ToolInvokeError> {
    if session_id.trim().is_empty() {
        Err(ToolInvokeError::Recoverable(
            "session_id must not be empty".to_string(),
        ))
    } else {
        Ok(session_id)
    }
}

fn parse_args<T: for<'de> Deserialize<'de>>(tool: &str, args: Value) -> Result<T, ToolInvokeError> {
    serde_json::from_value(args)
        .map_err(|error| ToolInvokeError::Recoverable(format!("invalid {tool} arguments: {error}")))
}

/// Merge a bounded read page into the wrapper object the tool returns. The
/// wrapper's serialized size (minus its closing brace) was reserved from the
/// page budget, so the combined result provably fits max_output_bytes:
/// merged = page + wrapper - 1 <= (max - wrapper + 1) + wrapper - 1 = max.
fn merge_page_into_wrapper(mut wrapper: Value, page: Value) -> Result<Value, ToolInvokeError> {
    let page_object = page
        .as_object()
        .ok_or_else(|| ToolInvokeError::Recoverable("read page must be an object".into()))?;
    let target = wrapper
        .as_object_mut()
        .expect("load wrapper is always an object");
    for (key, value) in page_object {
        target.insert(key.clone(), value.clone());
    }
    Ok(wrapper)
}

fn parse_prompt_args(args: Value) -> Result<PromptArgs, ToolInvokeError> {
    let parsed: PromptArgs = parse_args(SUBAGENT_SESSION_PROMPT_TOOL, args)?;
    crate::nats_session_metadata::EffectiveDeadline::resolve(
        Default::default(),
        None,
        crate::nats_session_metadata::CallTimeoutOverride::from_optional(parsed.timeout_secs),
        None,
        chrono::Utc::now(),
    )
    .map_err(|error| {
        ToolInvokeError::Recoverable(format!("invalid session_prompt arguments: {error}"))
    })?;
    Ok(parsed)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewSessionArgs {
    #[serde(default, rename = "__harnx_parent_session_id")]
    parent_session_id: Option<String>,
    #[serde(default, rename = "__harnx_tool_call_id")]
    tool_call_id: Option<String>,
    /// Optional child-session metadata carried into the first canonical
    /// record of the created session. Strict: execution overrides, raw
    /// extensions and unknown fields fail deserialization.
    #[serde(default)]
    metadata: Option<crate::nats_session_metadata::ChildSessionMetadataPatch>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PromptArgs {
    message: String,
    #[serde(default)]
    attachments: Option<Vec<String>>,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(
        default,
        deserialize_with = "harnx_core::config_data::deserialize_timeout_override"
    )]
    timeout_secs: Option<u64>,
    /// Optional child-session metadata update; on an existing session it
    /// applies before the prompt is dispatched, on a new one it lands in the
    /// first canonical record. Strict: execution overrides, raw extensions
    /// and unknown fields fail deserialization.
    #[serde(default)]
    metadata: Option<crate::nats_session_metadata::ChildSessionMetadataPatch>,
    #[serde(default, rename = "__harnx_parent_session_id")]
    parent_session_id: Option<String>,
    #[serde(default, rename = "__harnx_tool_call_id")]
    tool_call_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionArgs {
    session_id: String,
}

/// Task 4b: session_load accepts the shared bounded `read` object and an
/// optional prompt scope. Bounded is the default — an omitted `read` still
/// applies the shared defaults instead of loading the whole log.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LoadArgs {
    session_id: String,
    #[serde(default)]
    prompt_id: Option<String>,
    #[serde(default)]
    read: Option<session_read::ReadOptions>,
    /// Opt-in: also return bounded previews of the child's stored session
    /// variables under `metadata.variables`. Default false — no variable
    /// values or preview objects appear.
    #[serde(default)]
    include_variables: bool,
}

#[async_trait]
impl Toolset for SubagentToolset {
    fn can_replay(&self, tool: &str) -> bool {
        matches!(
            tool,
            SUBAGENT_SESSION_NEW_TOOL
                | SUBAGENT_SESSION_PROMPT_TOOL
                | SUBAGENT_SESSION_SEND_TOOL
                | SUBAGENT_SESSION_WAIT_TOOL
                | SUBAGENT_SESSION_LOAD_TOOL
                | SUBAGENT_SESSION_CANCEL_TOOL
        )
    }

    async fn replay(&self, invocation: ToolInvocation) -> Result<Value, ToolInvokeError> {
        // Cancel replays retain the checkpointed invocation target, so they
        // cannot interrupt a later independent run in the same conversation. `run_prompt` binds a
        // durable child handle and deduplicates its prompt by invocation
        // identity, so that reattaches instead of redelegating. `session_send`
        // replays reattach to the checkpointed session and return the original
        // handle instead of appending a second prompt; `session_wait` replays
        // re-observe the durable state, which repeated waits never consume.
        self.invoke_with_context(invocation).await
    }

    fn name(&self) -> &str {
        &self.server_name
    }

    fn tools(&self) -> Vec<ToolSpec> {
        tool_specs_with_policy(&self.agent, self.run_policy.as_ref())
    }

    async fn invoke(
        &self,
        tool: &str,
        args: Value,
        cancel: CancellationToken,
    ) -> Result<Value, ToolInvokeError> {
        if tool == SUBAGENT_SESSION_NEW_TOOL {
            self.session_new(args, cancel, standalone_context()).await
        } else if tool == SUBAGENT_SESSION_PROMPT_TOOL {
            self.session_prompt(args, cancel, standalone_context())
                .await
        } else if tool == SUBAGENT_SESSION_SEND_TOOL || tool == SUBAGENT_SESSION_WAIT_TOOL {
            // Both entry points require transport-attested context. Wait does
            // not require dispatch ownership, but hidden arguments cannot
            // replace that context on this standalone route.
            async_session::observation::send_or_wait(
                self,
                ToolInvocation {
                    tool: tool.to_string(),
                    args,
                    cancel,
                    context: standalone_context(),
                },
            )
            .await
        } else if tool == SUBAGENT_SESSION_LOAD_TOOL {
            self.session_load(args).await
        } else if tool == SUBAGENT_SESSION_CANCEL_TOOL {
            self.session_cancel(args, standalone_context()).await
        } else {
            Err(ToolInvokeError::Recoverable(format!(
                "unknown sub-agent tool: {tool}"
            )))
        }
    }

    async fn invoke_with_context(
        &self,
        mut invocation: ToolInvocation,
    ) -> Result<Value, ToolInvokeError> {
        normalize_invocation_parent(&mut invocation)?;
        match invocation.tool.as_str() {
            SUBAGENT_SESSION_NEW_TOOL => {
                self.session_new(invocation.args, invocation.cancel, invocation.context)
                    .await
            }
            SUBAGENT_SESSION_PROMPT_TOOL => {
                self.session_prompt(invocation.args, invocation.cancel, invocation.context)
                    .await
            }
            SUBAGENT_SESSION_SEND_TOOL => {
                async_session::observation::send(
                    self,
                    invocation.args,
                    invocation.cancel,
                    invocation.context,
                )
                .await
            }
            SUBAGENT_SESSION_WAIT_TOOL => {
                async_session::observation::wait(
                    self,
                    invocation.args,
                    invocation.cancel,
                    invocation.context,
                )
                .await
            }
            SUBAGENT_SESSION_CANCEL_TOOL => {
                self.session_cancel(invocation.args, invocation.context)
                    .await
            }
            _ => {
                self.invoke(&invocation.tool, invocation.args, invocation.cancel)
                    .await
            }
        }
    }

    /// Interrupt the child session an orphaned `session_prompt`/`session_new`
    /// call was running, by appending a `Cancel` to the CHILD's own log. Never
    /// created (no checkpoint recorded yet): nothing to interrupt.
    async fn cancel(&self, invocation: ToolInvocation) -> Result<(), ToolInvokeError> {
        // Async dispatch and observation own no child cancellation authority,
        // even when a cancelled inline wait has a dispatch checkpoint.
        if !matches!(
            invocation.tool.as_str(),
            SUBAGENT_SESSION_PROMPT_TOOL | SUBAGENT_SESSION_NEW_TOOL
        ) {
            return Ok(());
        }
        let Some(child) = invocation
            .context
            .checkpoint
            .as_ref()
            .and_then(|checkpoint| checkpoint["session_id"].as_str())
        else {
            return Ok(());
        };
        let parent = invocation
            .context
            .invoking_session_id
            .clone()
            .unwrap_or_default();
        let request = crate::nats_session::interrupt::InterruptRequest {
            session_id: harnx_core::session_identity::session_key(Some(&self.agent), child),
            cluster: self.route.cluster().to_string(),
            replicas: self.replicas,
            cancellation_id: uuid::Uuid::now_v7().to_string(),
            requested_by: format!("parent:{parent}"),
            reason: "parent interrupted".into(),
        };
        let entries = crate::nats_session_log::NatsSessionLog::new(
            self.jetstream.clone(),
            &request.session_id,
        )
        .load_events_async()
        .await
        .map_err(|error| ToolInvokeError::Recoverable(error.to_string()))?;
        let Some(prompt_seq) = self
            .session_metadata
            .invocation_prompt_seq(&request.session_id, &invocation.context.call_id, &entries)
            .await
            .map_err(|error| ToolInvokeError::Recoverable(error.to_string()))?
        else {
            return Ok(());
        };
        crate::nats_session::interrupt::interrupt_invocation(
            &self.jetstream,
            &self.client,
            self.route.activation_route(),
            request,
            prompt_seq,
        )
        .await
        .map(drop)
        .map_err(|error| {
            ToolInvokeError::Recoverable(format!("interrupt sub-agent '{child}': {error:#}"))
        })
    }
}

/// The server name an agent's sub-agent toolset registers under: the
/// agent's stem, without its package.
fn subagent_server_name(agent: &str) -> String {
    let stem = agent.rsplit_once('/').map_or(agent, |(_, stem)| stem);
    sanitize_for_tool_name(stem)
}

/// The registration an agent's sub-agent toolset publishes, built without
/// starting it, so its `<agent>_session_*` names can be known offline.
pub(crate) fn offline_registration(agent: &str) -> harnx_toolset::Registration {
    harnx_toolset::Registration {
        instructions_template: None,
        package: harnx_core::package_namespace::pkg_from_qualified(agent).map(str::to_string),
        config: String::new(),
        server: subagent_server_name(agent),
        tools: tool_specs_with_policy(agent, None),
        schema_version: 1,
        proto_version: 1,
        user_id: None,
        ownerless_only: false,
        connection_id: None,
    }
}

#[cfg(test)]
fn tool_specs(agent: &str) -> Vec<ToolSpec> {
    tool_specs_with_policy(agent, None)
}

fn tool_specs_with_policy(agent: &str, policy: Option<&TargetRunPolicy>) -> Vec<ToolSpec> {
    vec![
        session_new_spec(agent, policy),
        session_prompt_spec(agent, policy),
        async_session::session_send_spec(agent, policy),
        async_session::session_wait_spec(agent),
        session_id_tool_spec(agent, SessionIdTool::Load),
        session_id_tool_spec(agent, SessionIdTool::Cancel),
    ]
    .into_iter()
    .map(|spec| instructions::annotate(spec, agent, policy))
    .collect()
}

mod instructions;
pub(crate) use instructions::subagent_tool_prompt;

/// Resolved on the publishing worker, never from the caller's active agent.
#[derive(Clone, Debug)]
pub(crate) struct TargetRunPolicy {
    timeout_secs: u64,
    source: crate::nats_session_metadata::RunLimitsPolicySource,
}

impl TargetRunPolicy {
    pub(crate) fn resolve(config: &crate::config::Config, agent: &str) -> anyhow::Result<Self> {
        // retrieve_agent applies the same package patches used at worker admission.
        let target = config.retrieve_agent(agent)?;
        let admitted_at = chrono::Utc::now();
        let resolved = config.resolve_run_deadline(
            Some(&target),
            crate::nats_session_metadata::CallTimeoutOverride::Omitted,
            None,
            admitted_at,
        )?;
        Ok(Self {
            timeout_secs: u64::try_from(
                (resolved.deadline.ok_or_else(|| {
                    anyhow::anyhow!("resolved target policy has no finite deadline")
                })? - admitted_at)
                    .num_seconds(),
            )?,
            source: resolved.source,
        })
    }
}

fn allowance_description(policy: Option<&TargetRunPolicy>) -> String {
    match policy {
        Some(TargetRunPolicy {
            timeout_secs: seconds,
            source,
        }) => {
            use crate::nats_session_metadata::RunLimitsPolicySource;
            let source = match source {
                RunLimitsPolicySource::GlobalDefault => "global policy",
                RunLimitsPolicySource::TargetAgent { .. } => "target policy",
                RunLimitsPolicySource::ExplicitOverride => "call override",
                RunLimitsPolicySource::InheritedFrom { .. } => "inherited policy",
            };
            format!("Target local allowance: {seconds} seconds ({source}).")
        }
        None => {
            "Target configured local allowance unavailable; target worker resolves it at admission."
                .into()
        }
    }
}

fn policy_description(policy: Option<&TargetRunPolicy>) -> String {
    let allowance = allowance_description(policy);
    format!("Omit or pass zero unless a specific deadline is needed. {allowance} Omitted, null, zero or negative inherits target policy (fallback: 86400 seconds / 24 hours). Positive seconds override local allowance; inherited deadlines can shorten it.")
}

/// A truncated session ID, so the call header stays one short line.
/// The custom `truncate` filter takes a positional suffix; `end=''` raises
/// a template error and makes the transcript fall back to raw arguments.
const SHORT_SESSION_ID: &str = "{{ args.session_id | truncate(8, '') }}";

fn session_new_spec(agent: &str, policy: Option<&TargetRunPolicy>) -> ToolSpec {
    let mut properties = serde_json::Map::new();
    properties.insert("metadata".into(), child_metadata::metadata_object_schema());
    ToolSpec {
        cancellation_guarantee: Default::default(),
        name: SUBAGENT_SESSION_NEW_TOOL.to_string(),
        description: format!(
            "Create a new session on the '{agent}' agent. {} {}",
            allowance_description(policy) + " Uses target policy and the inherited deadline, which can shorten the allowance.",
            completed_output::HELP
        ),
        input_schema: json!({
            "type": "object",
            "properties": properties,
            "additionalProperties": false
        }),
        idempotent_hint: false,
        read_only_hint: false,
        timeout_secs: None,
        meta: None,
    }
    .without_request_timeout()
    .with_call_template(&format!("@ {agent} new session"))
    .with_kind(ToolProgressKind::Other)
}

fn session_prompt_spec(agent: &str, policy: Option<&TargetRunPolicy>) -> ToolSpec {
    ToolSpec {
            cancellation_guarantee: Default::default(),
        name: SUBAGENT_SESSION_PROMPT_TOOL.to_string(),
        description: format!(
            "Send a prompt to the '{agent}' agent. Omit session_id (or pass an empty/whitespace value) to start a new session with a generated ID — do this unless you are continuing an earlier session. To continue a session, pass the exact session_id returned by a prior session_prompt or session_new call. Session IDs are case-sensitive and local to this agent. Do not invent a session ID. Sub-agents return files by including cid: attachment URLs in their reply. {} {}", policy_description(policy), completed_output::HELP
        ),
        input_schema: json!({
            "type": "object",
            "properties": {
                "message": {
                    "type": "string",
                    "description": "The prompt message to send to the agent"
                },
                "attachments": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Optional list of cid: attachment URLs to pass to the sub-agent"
                },
                "session_id": {
                    "type": "string",
                    "description": "Optional. Omit (or pass an empty/whitespace value) to start a new session with a generated ID; this is the default. To continue an earlier session, pass the exact session_id returned by a prior session_prompt or session_new call. IDs are case-sensitive and local to this agent. Do not invent a session ID."
                },
                "timeout_secs": {
                    "type": "integer",
                    "description": policy_description(policy)
                },
                "metadata": child_metadata::metadata_object_schema()
            },
            "required": ["message"],
            "additionalProperties": false
        }),
        idempotent_hint: false,
        read_only_hint: false,
        timeout_secs: None,
        meta: None,
    }
    .without_request_timeout()
    .with_call_template(&format!(
        "@ {agent}{{% if args.session_id %}} [{SHORT_SESSION_ID}]{{% endif %}}\n{{{{ args.message }}}}"
    ))
    .with_kind(ToolProgressKind::Execute)
}

/// The two tools that take nothing but a session ID.
enum SessionIdTool {
    Load,
    Cancel,
}

impl SessionIdTool {
    fn tool_name(&self) -> &'static str {
        match self {
            Self::Load => SUBAGENT_SESSION_LOAD_TOOL,
            Self::Cancel => SUBAGENT_SESSION_CANCEL_TOOL,
        }
    }

    fn verb(&self) -> &'static str {
        match self {
            Self::Load => "load",
            Self::Cancel => "cancel",
        }
    }

    fn describe(&self, agent: &str) -> String {
        match self {
            Self::Load => format!(
                "Load one bounded, read-only page of events from an existing session on \
                 the '{agent}' agent. Loading never resumes, activates or repairs the session"
            ),
            Self::Cancel => format!("Cancel a running prompt on the '{agent}' agent"),
        }
    }

    /// Loading is a pure read that never resumes, activates or repairs the
    /// session; cancelling stops whatever it was doing.
    fn read_only(&self) -> bool {
        matches!(self, Self::Load)
    }
}

/// One-line `session_load` summary: prompt status when a `prompt_id` scoped the
/// page, the event count, and a continuation hint when more pages exist. The
/// full page stays in the result for the model and the detail view.
const LOAD_SUMMARY_ARM: &str = concat!(
    "{% if result.prompt_id %}{{ result.status | default('unknown', true) }}",
    "{% if result.terminal %} (terminal){% endif %} — {% endif %}",
    "{% if result.entry_index is defined %}",
    "entry {{ result.entry_index }}",
    "{% if result.continuation is defined and result.continuation is not none %}",
    " — more from byte {{ result.continuation.byte_offset }}{% endif %}",
    "{% else %}",
    "{% set count = result.events | default([]) | length %}",
    "{{ count }} event{{ 's' if count != 1 }}",
    "{% if result.next_index is defined and result.next_index is not none %}",
    " — more from index {{ result.next_index }}",
    "{% elif result.truncated %} — truncated{% endif %}",
    "{% endif %}",
);

/// One-line `session_cancel` summary naming the outcome.
const CANCEL_SUMMARY_ARM: &str = concat!(
    "{% if result.outcome == 'accepted' %}cancelled",
    "{% else %}{{ result.outcome | default('unknown', true) }}{% endif %}",
);

fn session_id_tool_spec(agent: &str, tool: SessionIdTool) -> ToolSpec {
    if matches!(tool, SessionIdTool::Load) {
        return session_load_spec(agent);
    }
    let verb = tool.verb();
    let kind = ToolProgressKind::Delete;
    ToolSpec {
        cancellation_guarantee: Default::default(),
        name: tool.tool_name().to_string(),
        description: tool.describe(agent),
        input_schema: json!({
            "type": "object",
            "properties": {
                "session_id": {
                    "type": "string",
                    "description": format!("The session ID to {verb}")
                }
            },
            "required": ["session_id"],
            "additionalProperties": false
        }),
        idempotent_hint: true,
        read_only_hint: tool.read_only(),
        timeout_secs: Some(60),
        meta: None,
    }
    .with_call_template(&format!("@ {agent} {verb} {SHORT_SESSION_ID}"))
    .with_result_template(&async_session::session_result_template(CANCEL_SUMMARY_ARM))
    .with_kind(kind)
}

/// Task 4b: session_load is a bounded, read-only inspection page, and the one
/// tool that reads a child's transcript (waits return only the final reply);
/// `prompt_id` restricts the page to one dispatched prompt's durable turn.
/// Plan #2970: every load also reports the child's current canonical metadata
/// under `metadata` (title, agent, created time, properties including the
/// recorded web URL, observed repositories), and `include_variables` adds
/// bounded previews of the stored session variables.
fn session_load_spec(agent: &str) -> ToolSpec {
    ToolSpec {
        cancellation_guarantee: Default::default(),
        name: SUBAGENT_SESSION_LOAD_TOOL.to_string(),
        description: format!(
            "Load one bounded, read-only page of events from an existing session on the \
             '{agent}' agent, plus the session's current metadata: its title, agent, \
             creation time, session properties (including web_session_url) and observed \
             repositories, under the result's 'metadata' field. metadata is null when the \
             session has no canonical metadata record. Pass include_variables to also get \
             bounded head/tail previews of the stored session variables with exact \
             omission counts; by default no variable values are returned. Never resumes, \
             activates, repairs or mutates the session. Events carry their source index; \
             page by passing the returned next_index as read.index_min on the next call, and \
             recover omitted content with read.entry_index and read.byte_offset. An \
             omitted read applies safe bounded defaults. With prompt_id the page is \
             restricted to one dispatched prompt's turn and the result reports its status \
             and terminal flag: this is how to check a prompt without waiting. The metadata \
             stays current even when the page is restricted to an older prompt. To wait for \
             it, use session_wait."
        ),
        input_schema: json!({
            "type": "object",
            "properties": {
                "session_id": {
                    "type": "string",
                    "description": "The session ID to load"
                },
                "prompt_id": {
                    "type": "string",
                    "description": "Optional: restrict the page to one dispatched prompt's turn \
                                    (its original prompt through its first terminal). Validated \
                                    against the durable admission; later turns are excluded."
                },
                "include_variables": {
                    "type": "boolean",
                    "description": "Optional: also return bounded previews of the child's stored \
                                    session variables under metadata.variables. Each preview has \
                                    head, tail, total_bytes and omitted_bytes; at most eight \
                                    entries are returned, sorted by name, whole names only. Default \
                                    false: no variable values are returned."
                },
                "read": session_read::read_object_schema(),
            },
            "required": ["session_id"],
            "additionalProperties": false
        }),
        idempotent_hint: true,
        read_only_hint: true,
        timeout_secs: Some(60),
        meta: None,
    }
    .with_call_template(&format!("@ {agent} load {SHORT_SESSION_ID}"))
    .with_result_template(&async_session::session_result_template(LOAD_SUMMARY_ARM))
    .with_kind(ToolProgressKind::Read)
    .with_coalesce(harnx_toolset::CoalesceRule::new(["session_id"]))
}

fn standalone_context() -> ToolInvocationContext {
    ToolInvocationContext {
        call_id: uuid::Uuid::now_v7().to_string(),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_load_declares_session_coalesce_rule() {
        assert_eq!(
            session_load_spec("pkg/helper").coalesce_rule(),
            Ok(Some(harnx_toolset::CoalesceRule::new(["session_id"])))
        );
    }

    #[test]
    fn blank_transport_scope_is_not_reinserted_as_parent_argument() {
        let context = ToolInvocationContext {
            call_id: "blank-scope".into(),
            invoking_session_id: Some("  ".into()),
            invoking_session: Some(harnx_toolset::SessionRef {
                agent: Some("parent-agent".into()),
                session_id: "parent".into(),
            }),
            ..Default::default()
        };
        let trusted = harnx_core::session_identity::session_key(Some("parent-agent"), "parent");
        for tool in [SUBAGENT_SESSION_NEW_TOOL, SUBAGENT_SESSION_PROMPT_TOOL] {
            let mut invocation = ToolInvocation {
                tool: tool.into(),
                args: json!({}),
                context: context.clone(),
                cancel: CancellationToken::new(),
            };
            normalize_invocation_parent(&mut invocation).unwrap();
            assert!(
                invocation.args.get("__harnx_parent_session_id").is_none(),
                "{tool}: blank scope must not be inserted: {}",
                invocation.args
            );
            let supplied = invocation
                .args
                .get("__harnx_parent_session_id")
                .and_then(Value::as_str);
            assert_eq!(
                checked_parent_scope(&invocation.context, supplied).unwrap(),
                Some(trusted.clone()),
                "{tool}: handler resolves the trusted parent"
            );
        }
    }

    #[tokio::test]
    async fn child_without_parent_identity_uses_worker_route_default() {
        harnx_core::require_nextest();
        let Some((url, mut nats, _store_dir)) = super::super::tests::spawn_test_nats().await else {
            return;
        };
        let toolset =
            std::sync::Arc::try_unwrap(super::super::tests::test_subagent_toolset(&url).await)
                .ok()
                .expect("test owns the toolset")
                .with_default_user_id(Some("cluster-default".into()));
        let config = toolset.session_config(None, None, None).await.unwrap();
        assert_eq!(
            config.initializer.properties.text("user_id"),
            Some("cluster-default")
        );
        let id = crate::utils::session_name::reserve_invocation_session_id(
            &toolset.session_metadata,
            &config.initializer,
            "new-child",
            1_735_689_600_000,
        )
        .await
        .unwrap();
        let child = toolset.create_session(Some(id), None, None).await.unwrap();
        let record = child
            .metadata_store()
            .get(child.storage_key())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            crate::nats_session_metadata::session_properties(&record.metadata)
                .unwrap()
                .text("user_id"),
            Some("cluster-default")
        );
        let _ = nats.kill();
        let _ = nats.wait();
    }

    #[test]
    fn generates_six_agent_session_tools_with_stable_schemas() {
        let tools = tool_specs("pkg/helper");
        assert_eq!(
            tools
                .iter()
                .map(|tool| tool.name.as_str())
                .collect::<Vec<_>>(),
            vec![
                "session_new",
                "session_prompt",
                "session_send",
                "session_wait",
                "session_load",
                "session_cancel",
            ]
        );
        assert_eq!(
            tools[0].input_schema,
            json!({
                "type": "object",
                "properties": { "metadata": tool_specs_metadata_schema() },
                "additionalProperties": false
            })
        );
        assert_eq!(tools[1].input_schema["required"], json!(["message"]));
        assert_eq!(
            tools[1].input_schema["properties"]["attachments"]["type"],
            "array"
        );
        assert_eq!(
            tools[1].input_schema["properties"]["attachments"]["items"]["type"],
            "string"
        );
        assert!(tools[1].description.contains("cid: attachment URLs"));
        assert_eq!(
            tools[1].input_schema["properties"]["timeout_secs"]["type"],
            "integer"
        );
        assert!(tools[1].input_schema["properties"]
            .get("token_budget")
            .is_none());
        assert!(tools[1].input_schema["properties"]["timeout_secs"]
            .get("minimum")
            .is_none());
        // Async delegation: send keeps prompt's message contract plus the
        // nested wait object; wait requires the exact durable handle.
        assert_eq!(tools[2].input_schema["required"], json!(["message"]));
        assert!(
            tools[2].input_schema["properties"]["wait"].is_object(),
            "send schema must expose the nested wait object"
        );
        assert_eq!(
            tools[3].input_schema["required"],
            json!(["session_id", "prompt_id"])
        );
        assert_eq!(tools[4].input_schema["required"], json!(["session_id"]));
        assert_eq!(tools[5].input_schema["required"], json!(["session_id"]));
        assert_eq!(tools[0].timeout_secs, Some(0));
        assert_eq!(tools[1].timeout_secs, Some(0));
        assert_eq!(tools[2].timeout_secs, Some(0));
        assert_eq!(tools[3].timeout_secs, Some(0));
    }

    /// The strict `metadata` object schema all three write tools advertise.
    fn tool_specs_metadata_schema() -> Value {
        child_metadata::metadata_object_schema()
    }

    /// `session_new`, `session_prompt` and `session_send` all advertise the
    /// same strict metadata object: only title/variables/properties, no
    /// unknown fields.
    #[test]
    fn write_tools_advertise_the_strict_metadata_object() {
        let tools = tool_specs("pkg/helper");
        let expected = tool_specs_metadata_schema();
        for tool in tools.iter().take(3) {
            assert_eq!(tool.input_schema["properties"]["metadata"], expected);
        }
    }

    /// Execution overrides, raw extensions, unknown fields and read-only
    /// identity properties are rejected at the tool boundary, before any
    /// reservation or mutation; an empty metadata object behaves exactly
    /// like an absent one.
    #[test]
    fn metadata_argument_is_strict_and_empty_metadata_behaves_like_absence() {
        for bad in [
            json!({"message": "hi", "metadata": {"overrides": {"model": "gpt"}}}),
            json!({"message": "hi", "metadata": {"extensions": {"ns": {}}}}),
            json!({"message": "hi", "metadata": {"unknown_field": 1}}),
            json!({"message": "hi", "metadata": {"title": {"value": "t", "surprise": true}}}),
            json!({"message": "hi", "metadata": {"variables": {"a": {"nested": 1}}}}),
            json!({"message": "hi", "metadata": {"properties": {"unknown top": 1}}}),
        ] {
            assert!(parse_prompt_args(bad.clone()).is_err(), "{bad}");
        }

        // Read-only identity properties deserialize fine but fail the
        // validated patch extraction, which the handlers run before any
        // reservation or mutation.
        let readonly = json!({"message": "hi", "metadata": {"properties": {"set": [{"name": "user_id", "value": "x"}]}}});
        let parsed = parse_prompt_args(readonly).unwrap();
        assert!(
            child_metadata::extract(parsed.metadata).is_err(),
            "read-only identity property must be rejected before mutation"
        );
        let parsed = parse_prompt_args(json!({"message": "hi", "metadata": {}})).unwrap();
        assert!(
            child_metadata::extract(parsed.metadata).unwrap().is_none(),
            "empty metadata behaves like an absent one"
        );
        let absent = parse_prompt_args(json!({"message": "hi"})).unwrap();
        assert!(child_metadata::extract(absent.metadata).unwrap().is_none());
        let valid = parse_prompt_args(json!({
            "message": "hi",
            "metadata": {
                "title": {"value": "  Plan review  ", "manual": true},
                "variables": [{"name": "topic", "value": "rust"}, {"name": "empty", "value": ""}],
                "properties": {"set": [{"name": "customer", "value": "acme", "inherit": true}]}
            }
        }))
        .unwrap();
        let patch = child_metadata::extract(valid.metadata).unwrap().unwrap();
        assert!(patch.validate().is_ok());
    }

    /// The `session_prompt` descriptions must steer models toward omitting
    /// `session_id` and must not suggest inventing one (regression guard for
    /// GitHub issue #1993 / the wording changed in #1894).
    #[test]
    fn session_prompt_descriptions_discourage_invented_ids() {
        let tools = tool_specs("pkg/helper");
        let prompt = &tools[1];

        let tool_description = prompt.description.as_str();
        let param_description = prompt.input_schema["properties"]["session_id"]["description"]
            .as_str()
            .expect("session_id description should be a string");

        for description in [tool_description, param_description] {
            assert!(
                description.contains("Do not invent"),
                "description should warn against inventing IDs: {description:?}"
            );
            assert!(
                description.contains("Omit") || description.contains("omit"),
                "description should tell the model it can omit session_id: {description:?}"
            );
            assert!(
                !description.contains("review-12345"),
                "description should not suggest a made-up example ID: {description:?}"
            );
            assert!(
                !description.to_lowercase().contains("unused id"),
                "description should not invite supplying an unused ID: {description:?}"
            );
        }
    }

    /// Without a `call_template` the client renders a YAML dump of the
    /// arguments, which for `session_prompt` means the whole prompt body.
    fn call_templates(agent: &str) -> Vec<String> {
        tool_specs(agent)
            .iter()
            .map(|tool| {
                tool.meta
                    .as_ref()
                    .and_then(|meta| meta.get("call_template"))
                    .and_then(Value::as_str)
                    .unwrap_or_else(|| panic!("tool '{}' has no call_template", tool.name))
                    .to_string()
            })
            .collect()
    }

    /// The call templates every agent's six session tools should advertise,
    /// with `display` rendered into the leading `@ <agent>` mention.
    fn expected_call_templates(display: &str) -> Vec<String> {
        [
            format!("@ {display} new session"),
            format!(
                "@ {display}{{% if args.session_id %}} [{{{{ args.session_id | truncate(8, '') }}}}]{{% endif %}}\n{{{{ args.message }}}}"
            ),
            format!(
                "@ {display}{{% if args.session_id %}} [{{{{ args.session_id | truncate(8, '') }}}}]{{% endif %}}\n{{{{ args.message }}}}"
            ),
            format!(
                "@ {display} [{{{{ args.session_id | truncate(8, '') }}}}] wait {{{{ args.prompt_id | truncate(8, '') }}}}"
            ),
            format!("@ {display} load {{{{ args.session_id | truncate(8, '') }}}}"),
            format!("@ {display} cancel {{{{ args.session_id | truncate(8, '') }}}}"),
        ]
        .to_vec()
    }

    /// A packaged agent shows its canonical `pkg/agent` name, not the sanitized
    /// tool-name form (`pkg__agent`) used for routing.
    #[test]
    fn every_session_tool_advertises_a_call_template() {
        assert_eq!(
            call_templates("pkg/helper"),
            expected_call_templates("pkg/helper")
        );
    }

    /// A top-level (non-packaged) agent name has no `/`, so it renders unchanged.
    #[test]
    fn call_templates_use_a_bare_agent_name_unchanged() {
        assert_eq!(call_templates("helper"), expected_call_templates("helper"));
    }

    #[test]
    fn local_subagent_sessions_reuse_the_parent_workers_target_route() {
        let activation = SessionActivationRoute::WorkerTargeted {
            session_scope: "__local__".to_string(),
            worker_id: "local-parent".to_string(),
        };
        let route = SubagentSessionRoute::new("__local__", activation.clone());

        let config = route.session_config("helper", Some("child".to_string()));

        assert_eq!(config.cluster, "__local__");
        assert_eq!(config.initializer.agent_name(), Some("helper"));
        assert_eq!(config.session_id.as_deref(), Some("child"));
        assert_eq!(config.activation_route, activation);
    }

    #[test]
    fn cloud_subagent_sessions_keep_cluster_shared_activation() {
        let route = SubagentSessionRoute::new("prod", SessionActivationRoute::ClusterShared);

        let config = route.session_config("helper", Some("child".to_string()));

        assert_eq!(config.cluster, "prod");
        assert_eq!(
            config.activation_route,
            SessionActivationRoute::ClusterShared
        );
    }

    fn result_template_of(spec: &ToolSpec) -> String {
        spec.meta
            .as_ref()
            .and_then(|meta| meta.get("result_template"))
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("tool '{}' has no result_template", spec.name))
            .to_string()
    }

    fn render_result_template(template: &str, result: &Value) -> String {
        let rendered =
            harnx_core::tool::render_tool_result_template(template, result, "raw fallback")
                .unwrap();
        assert_eq!(rendered.lines().count(), 1, "{rendered}");
        rendered
    }

    #[test]
    fn load_result_template_summarizes_the_page() {
        let template = result_template_of(&session_load_spec("pkg/helper"));
        for (result, expected) in [
            (
                json!({
                    "session_id": "ab12cd", "events": [{}, {}, {}],
                    "truncated": false, "next_index": 42
                }),
                "3 events — more from index 42",
            ),
            (
                json!({
                    "session_id": "ab12cd", "events": [],
                    "truncated": false, "next_index": 0
                }),
                "0 events — more from index 0",
            ),
            (
                json!({
                    "entry_index": 7, "type": "message", "text": "part of event",
                    "total_bytes": 1024, "truncated": true,
                    "continuation": {"entry_index": 7, "byte_offset": 512},
                    "omitted_ranges": []
                }),
                "entry 7 — more from byte 512",
            ),
            (
                json!({
                    "session_id": "ab12cd", "events": [{}],
                    "truncated": false, "next_index": null
                }),
                "1 event",
            ),
            (
                json!({"session_id": "ab12cd", "events": [], "truncated": true}),
                "0 events — truncated",
            ),
            (
                json!({
                    "session_id": "ab12cd", "prompt_id": "long-prompt-id",
                    "status": "pending", "terminal": false,
                    "events": [{}, {}], "truncated": false, "next_index": null
                }),
                "pending — 2 events",
            ),
            (
                json!({
                    "session_id": "ab12cd", "prompt_id": "long-prompt-id",
                    "status": "completed", "terminal": true,
                    "events": [], "truncated": false, "next_index": null
                }),
                "completed (terminal) — 0 events",
            ),
            (
                json!({"is_error": true, "error": "log unavailable\r\nretry"}),
                "log unavailable  retry",
            ),
            (
                json!({"error": "tool execution failed: worker unavailable"}),
                "tool execution failed: worker unavailable",
            ),
            (json!({"is_error": true}), "raw fallback"),
        ] {
            assert_eq!(render_result_template(&template, &result), expected);
        }
    }

    #[test]
    fn cancel_result_template_names_the_outcome() {
        let template =
            result_template_of(&session_id_tool_spec("pkg/helper", SessionIdTool::Cancel));
        for (result, expected) in [
            (
                json!({"outcome": "accepted", "cancel_seq": 3, "session_id": "ab12cd"}),
                "cancelled",
            ),
            (
                json!({"outcome": "already_interrupted", "cancel_seq": 7, "session_id": "ab12cd"}),
                "already_interrupted",
            ),
            (json!({"outcome": "idle", "session_id": "ab12cd"}), "idle"),
            (json!({}), "unknown"),
            (json!({"is_error": true, "error": "no log"}), "no log"),
            (
                json!({"error": "tool execution failed: worker unavailable"}),
                "tool execution failed: worker unavailable",
            ),
        ] {
            assert_eq!(render_result_template(&template, &result), expected);
        }
    }

    #[test]
    fn all_subagent_tools_declare_correct_kind() {
        let tools = tool_specs("pkg/helper");
        let tool_map: std::collections::HashMap<_, _> =
            tools.iter().map(|s| (s.name.as_str(), s)).collect();

        assert_eq!(
            tool_map.get(SUBAGENT_SESSION_NEW_TOOL).unwrap().kind(),
            Some(ToolProgressKind::Other),
            "'session_new' should have Other kind"
        );
        assert_eq!(
            tool_map.get(SUBAGENT_SESSION_PROMPT_TOOL).unwrap().kind(),
            Some(ToolProgressKind::Execute),
            "'session_prompt' should have Execute kind"
        );
        assert_eq!(
            tool_map.get(SUBAGENT_SESSION_SEND_TOOL).unwrap().kind(),
            Some(ToolProgressKind::Execute),
            "'session_send' is a launcher and should have Execute kind"
        );
        assert_eq!(
            tool_map.get(SUBAGENT_SESSION_WAIT_TOOL).unwrap().kind(),
            Some(ToolProgressKind::Read),
            "'session_wait' should have Read progress kind"
        );
        assert_eq!(
            tool_map.get(SUBAGENT_SESSION_LOAD_TOOL).unwrap().kind(),
            Some(ToolProgressKind::Read),
            "'session_load' should have Read kind"
        );
        assert_eq!(
            tool_map.get(SUBAGENT_SESSION_CANCEL_TOOL).unwrap().kind(),
            Some(ToolProgressKind::Delete),
            "'session_cancel' should have Delete kind"
        );
    }

    /// Progress hints stay conservative where behavior is not strictly pure:
    /// `session_wait` may perform one idempotent activation repair per call,
    /// so it cannot claim read-only even though it is classified Read for
    /// progress purposes. `session_load` is a pure read. `session_send`
    /// dispatches and is neither read-only nor idempotent.
    #[test]
    fn subagent_tool_hints_are_conservative() {
        let tools = tool_specs("pkg/helper");
        let tool_map: std::collections::HashMap<_, _> =
            tools.iter().map(|s| (s.name.as_str(), s)).collect();

        let send = tool_map.get(SUBAGENT_SESSION_SEND_TOOL).unwrap();
        assert!(!send.read_only_hint);
        assert!(!send.idempotent_hint);

        let wait = tool_map.get(SUBAGENT_SESSION_WAIT_TOOL).unwrap();
        assert!(
            !wait.read_only_hint,
            "wait can repair activation, so it must not claim read-only"
        );
        assert!(!wait.idempotent_hint);

        let load = tool_map.get(SUBAGENT_SESSION_LOAD_TOOL).unwrap();
        assert!(load.read_only_hint);
        assert!(load.idempotent_hint);
    }
}
