pub use crate::transcript_snapshot::SessionCompaction;
#[cfg(test)]
use ag_ui_core::event::Event;
use ag_ui_core::types::ids::RunId;
use ag_ui_core::types::message::Message as AgUiMessage;
use chrono::{DateTime, Utc};
use harnx_core::abort::AbortSignal;
use harnx_runtime::{
    config::LOCAL_CLUSTER_KEY, nats_session::CompactSubmit, nats_session::InterruptOutcome,
};
use tokio::sync::{mpsc, oneshot};

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct ResolvedAgentTarget {
    agent: String,
    cluster: String,
}

impl ResolvedAgentTarget {
    pub fn new(agent: impl Into<String>, cluster: impl Into<String>) -> Self {
        Self {
            agent: agent.into(),
            cluster: cluster.into(),
        }
    }

    pub fn local(agent: impl Into<String>) -> Self {
        Self::new(agent, LOCAL_CLUSTER_KEY)
    }

    pub fn agent(&self) -> &str {
        &self.agent
    }

    pub fn cluster(&self) -> &str {
        &self.cluster
    }

    pub fn display_ref(&self) -> String {
        self.display_ref_with_default_cluster(None)
    }

    /// Return a display reference, omitting the cluster suffix when the agent
    /// belongs to the given default cluster.
    ///
    /// In cluster-client mode (`HARNX_NATS_SERVER=<cluster>`), agents on that
    /// cluster are displayed without the `@<cluster>` suffix because it's
    /// implied. This matches the routing behavior where bare names resolve to
    /// the default cluster via `normalize_agent_reference`.
    ///
    /// Local targets (`__local__`) are always shown bare, matching `display_ref()`.
    pub fn display_ref_with_default_cluster(&self, default_cluster: Option<&str>) -> String {
        harnx_runtime::web_url::agent_display_ref(&self.agent, &self.cluster, default_cluster)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct SessionKey {
    target: ResolvedAgentTarget,
    pub session: String,
}

impl SessionKey {
    pub fn new(target: ResolvedAgentTarget, session: impl Into<String>) -> Self {
        Self {
            target,
            session: session.into(),
        }
    }

    pub fn local(agent: impl Into<String>, session: impl Into<String>) -> Self {
        Self::new(ResolvedAgentTarget::local(agent), session)
    }

    pub fn target(&self) -> &ResolvedAgentTarget {
        &self.target
    }

    pub fn agent(&self) -> &str {
        self.target.agent()
    }

    pub fn cluster(&self) -> &str {
        self.target.cluster()
    }

    pub fn display_ref(&self) -> String {
        self.target.display_ref()
    }

    pub fn session(&self) -> &str {
        &self.session
    }

    /// NATS storage key for this session.
    ///
    /// **Invariant:** The storage key uses only the bare agent name and session ID.
    /// The cluster determines which JetStream namespace/store to use, but is deliberately
    /// excluded from the key itself. Putting the cluster (or `agent@cluster` string) into
    /// the storage key would break CLI/TUI compatibility and mis-route storage.
    /// The cluster *does* participate in `Eq`/`Hash` for actor isolation (local and remote
    /// sessions with the same agent+id are distinct actors), but storage keys are
    /// cluster-scoped by namespace, not key content.
    pub fn storage_key(&self) -> String {
        harnx_core::session_identity::session_key(Some(self.agent()), self.session())
    }
}

#[derive(Clone)]
pub struct SessionHandle {
    pub tx: mpsc::Sender<SessionCommand>,
    /// Identifies which actor incarnation this handle talks to. A registry entry can be
    /// replaced by a fresh actor for the same key, and the outgoing actor must only remove
    /// its own entry — never its replacement's.
    ///
    /// Holding a clone of a handle also keeps its actor alive: the idle reap only fires while
    /// the registry's own sender is the last one, so a long-lived clone pins the actor.
    pub(crate) actor_id: u64,
}

pub(crate) struct ActiveRun {
    pub(crate) run_id: RunId,
    #[allow(dead_code)]
    pub(crate) started_at: DateTime<Utc>,
    pub(crate) abort_signal: AbortSignal,
    pub(crate) inject_tx: Option<mpsc::Sender<String>>,
}

pub(crate) struct PendingPrompt {
    pub(crate) text: String,
    pub(crate) options: SessionPromptOptions,
}

pub(crate) type PromptReceipt = Box<harnx_runtime::nats_session::ObservedPrompt>;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionPromptOptions {
    pub(crate) runtime_parent: Option<Box<harnx_runtime::nats_session_metadata::RunLimitsRecord>>,
    pub(crate) admitted: Option<PromptReceipt>,
    pub working_dir: Option<std::path::PathBuf>,
    pub attachment_refs: Vec<String>,
    /// The Web UI base inferred from the request the prompt came through,
    /// which the session records as its address unless a public URL is
    /// configured.
    pub web_base_url: Option<String>,
    /// Identity resolved from this prompt's HTTP request. Used only when metadata is created.
    pub user_id: Option<String>,
    /// Caller principals resolved from this prompt's HTTP request, recorded
    /// read-only when metadata is created. Handoff dispatch copies the source
    /// session's identity instead.
    pub(crate) user_principals: Option<harnx_core::user_principals::UserPrincipals>,
    /// Maximum run duration in seconds. Omitted, null, zero, or negative inherit
    /// the target agent's run limits policy. Positive values shorten that policy;
    /// they cannot extend beyond the configured limit.
    pub timeout_secs: Option<u64>,
}

/// All guarded entry points require the timestamp of the authorized record.
pub enum GuardedRequest {
    /// Confirm the actor's pinned observer before routing a guarded control.
    BindIncarnation(oneshot::Sender<Option<DateTime<Utc>>>),
    Subscribe(oneshot::Sender<SubscribeResult>),
    Get(oneshot::Sender<SessionInfo>),
}

pub enum SessionCommand {
    Guarded {
        authorized: DateTime<Utc>,
        request: GuardedRequest,
    },
    Subscribe {
        reply: oneshot::Sender<SubscribeResult>,
    },
    Prompt {
        text: String,
        options: SessionPromptOptions,
        reply: oneshot::Sender<PromptResult>,
    },
    Cancel {
        reply: oneshot::Sender<Result<InterruptOutcome, String>>,
    },
    Compact {
        reply: oneshot::Sender<Result<CompactSubmit, String>>,
    },
    HitlApprovalDecision {
        tool_call_id: String,
        approved: bool,
        note: Option<String>,
        reply: oneshot::Sender<Result<bool, String>>,
    },
    HitlApprovalDecisionExact {
        request: harnx_runtime::ApprovalRef,
        approved: bool,
        note: Option<String>,
        reply: oneshot::Sender<Result<harnx_runtime::HitlDecisionOutcome, String>>,
    },
    InteractionResponse {
        interaction_id: String,
        request_seq: u64,
        response: harnx_core::interaction::InteractionResponse,
        reply: oneshot::Sender<
            Result<harnx_runtime::interactions::InteractionDecisionOutcome, String>,
        >,
    },
    SurfaceAction {
        submission: harnx_runtime::surfaces::SurfaceActionSubmission,
        reply: oneshot::Sender<Result<harnx_runtime::surfaces::SurfaceActionOutcome, String>>,
    },
    Observe {
        reply: oneshot::Sender<SubscribeResult>,
    },
    Get {
        reply: oneshot::Sender<SessionInfo>,
    },
    Unsubscribe,
    #[cfg(test)]
    EmitTestEvent {
        event: Event,
    },
    #[cfg(test)]
    Panic,
}

#[cfg(test)]
mod identity_tests {
    use super::*;

    #[test]
    fn display_ref_omits_local_cluster_and_includes_remote_cluster() {
        assert_eq!(ResolvedAgentTarget::local("atlas").display_ref(), "atlas");
        assert_eq!(
            ResolvedAgentTarget::new("atlas", "shared").display_ref(),
            "atlas@shared"
        );
    }

    #[test]
    fn display_ref_with_default_cluster_hides_suffix_for_default() {
        // Agent on default cluster shows bare name
        let target = ResolvedAgentTarget::new("atlas", "shared");
        assert_eq!(
            target.display_ref_with_default_cluster(Some("shared")),
            "atlas"
        );

        // Agent on non-default cluster keeps suffix
        let other = ResolvedAgentTarget::new("atlas", "other");
        assert_eq!(
            other.display_ref_with_default_cluster(Some("shared")),
            "atlas@other"
        );

        // No default cluster (not in cluster-client mode) falls back to display_ref
        assert_eq!(
            target.display_ref_with_default_cluster(None),
            "atlas@shared"
        );
        assert_eq!(other.display_ref_with_default_cluster(None), "atlas@other");

        // Local cluster (__local__) always shows bare name, even with a default cluster
        let local = ResolvedAgentTarget::local("atlas");
        assert_eq!(
            local.display_ref_with_default_cluster(Some("shared")),
            "atlas"
        );
        assert_eq!(local.display_ref_with_default_cluster(None), "atlas");
    }

    #[test]
    fn cluster_scopes_actor_identity_but_not_storage_key() {
        let local = SessionKey::local("atlas", "review-12345");
        let remote = SessionKey::new(ResolvedAgentTarget::new("atlas", "shared"), "review-12345");

        assert_ne!(local, remote);
        assert_eq!(local.storage_key(), remote.storage_key());
        assert_eq!(
            local.storage_key(),
            harnx_core::session_identity::session_key(Some("atlas"), "review-12345")
        );
    }
}
pub struct SubscribeResult {
    pub(crate) observer_error: Option<String>,
    pub(crate) snapshot: crate::transcript_snapshot::HistorySnapshot,
    pub history_warnings: Vec<String>,
    pub state: SessionState,
    pub events: crate::local_events::LocalEventReceiver,
    pub(crate) observer: Option<std::sync::Arc<crate::local_observer::LocalObserver>>,
    /// Durable log entries for control-state hydration (promptless attach).
    /// Populated by the session actor when refreshing history from NATS.
    pub log_entries: Option<Vec<(u64, harnx_core::session::SessionLogEntry)>>,
    /// Session tokens usage for augmenting hydrated usage events with context fields.
    /// Captured during `refresh_history_snapshot` from the reconstructed session.
    pub tokens_usage: Option<crate::ag_ui::UsageContextSnapshot>,
    /// Canonical metadata state used to reconstruct a fresher attached history without reloading it.
    pub session_base: Option<harnx_core::session::Session>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PromptResult {
    Accepted {
        run_id: String,
        message_id: Option<String>,
    },
    Enqueued {
        run_id: String,
        message_id: Option<String>,
    },
    Rejected {
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionCapabilities {
    pub can_prompt: bool,
    pub can_cancel: bool,
    pub supports_snapshot: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SessionInfo {
    pub state: SessionState,
    /// A worker holds this session's lease, so its turn is running somewhere
    /// even when `state` has no run this server started.
    pub worker_active: bool,
    pub history_snapshot: Vec<AgUiMessage>,
    pub history_reasoning: crate::history_projection::HistoryReasoning,
    pub history_tool_coalesce: crate::history_projection::HistoryToolCoalesce,
    pub history_runtime_notes: crate::history_projection::HistoryRuntimeNotes,
    pub compaction: Option<SessionCompaction>,
    pub history_warnings: Vec<String>,
    pub capabilities: SessionCapabilities,
    /// How the most recent turn ended; `None` until one has.
    pub(crate) last_turn: Option<crate::last_turn::LastTurn>,
    /// `created_at` of the metadata incarnation the answering actor is
    /// attached to; `None` without an attached observer.
    pub(crate) incarnation: Option<chrono::DateTime<chrono::Utc>>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum SessionState {
    Idle,
    /// Durable input still needs a worker; this actor doesn't own its run.
    Pending,
    /// Durable input has waited past its worker deadline with no lease to cover
    /// it, so no live worker is running the turn. Derived on each read, never
    /// cached as settled truth: a worker that later claims the prompt turns the
    /// state back to running.
    Stalled {
        prompt_seq: u64,
        reason: StallReason,
    },
    Running {
        run_id: String,
        started_at: DateTime<Utc>,
    },
    /// The interrupt is being appended to the session log, or the append failed
    /// and nobody knows yet whether the turn was stopped.
    Interrupting,
    /// A `Cancel` is in the log at `cancel_seq`; the turn it stopped is over as
    /// far as this session is concerned.
    Interrupted {
        cancel_seq: u64,
    },
    /// Durable HITL gate derived from unmatched approval requests in the session log.
    AwaitingApproval {
        pending: Box<PendingInterrupt>,
    },
}

/// Why a stalled turn has no worker running it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StallReason {
    /// No worker ever wrote for the turn, and the prompt has been waiting
    /// longer than the lease-acquisition timeout.
    Unclaimed,
    /// A worker wrote for the turn, then its lease disappeared and the
    /// follower watchdog's grace has passed since its last durable write.
    WorkerLost,
}

impl StallReason {
    pub fn as_str(&self) -> &'static str {
        match self {
            StallReason::Unclaimed => "unclaimed",
            StallReason::WorkerLost => "worker_lost",
        }
    }
}

/// Minimal AG-UI interrupt view. Worker continuation state remains in the durable log.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingInterrupt {
    pub metadata: serde_json::Value,
}
