//! Session driver for NATS agents (agent@cluster).
//!
//! The client posts the user message + control commands to NATS and renders
//! events from the fan-out — it does not run `run_agent_loop` itself. A
//! separate `harnx-worker --cluster <key>` daemon executes the turn.
//!
//! ## Architecture
//!
//! ```text
//! [Client]                                   [Worker Daemon]
//!    |                                            |
//!    |--1. Append user message (durable)--------->|
//!    |                                            |
//!    |--2. SessionEventStream::attach()           |
//!    |    (subscribe-first, then history)         |
//!    |                                            |
//!    |--3. publish_session_activate()------------>|-- wake up
//!    |                                            |-- claim lease
//!    |                                            |-- run_agent_loop
//!    |<----------- advisory events ---------------|
//!    |                                            |-- append final state
//!    |--4. Observe durable TurnEnd ---------------|
//!    |                                            |
//!    |--5. Return final response                  |
//! ```
//!
//! ## Turn completion detection
//!
//! New workers append a durable `TurnEnd` after the complete model/tool/hook
//! loop, including the highest user-message sequence it consumed. That marker
//! is the authoritative success boundary. An assistant row and `Turn::Ended`
//! advisory may precede a durable Error, so neither completes a follower.
//! Root stop acceptance completes interruption independently of physical cleanup.

use anyhow::{Context, Result};
use async_nats::jetstream;
use harnx_core::event::{AgentEvent, AgentEventSink, ModelEvent, SessionEvent, UserEvent};
use harnx_core::message::{MessageContent, MessageRole};
use harnx_core::session::SessionLogEntry;
use harnx_core::session_reconstruct::{active_context_window, ActiveContextWindow};
use harnx_core::tool::{ToolCall, ToolDeclaration};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use crate::nats_event_sink::SessionEventStream;
use crate::nats_session_log::NatsSessionLog;
use crate::nats_session_metadata::{SessionInitializer, SessionMetadataStore};
use crate::nats_worker::{
    publish_control_command, publish_session_activate, publish_targeted_session_activate,
    ControlCommand, LocalWorkerTarget, SessionActivate, SessionActivationRoute,
};
use crate::utils::AbortSignal;
mod compaction_request;
#[cfg(test)]
mod compaction_request_tests;
mod completion;
// Async dispatch is wired into discovery in a later change.
#[allow(dead_code)]
pub(crate) mod dispatch;
mod follow;
pub use follow::{FollowBoundary, FollowBoundaryOptions};
mod hitl;
mod hitl_decision;
mod interaction_decision;
mod metadata;
pub use hitl::{
    ApprovalRef, HitlDecisionOutcome, HitlDecisionReceipt, PendingHitlApproval, PromptProgress,
};
use metadata::ensure_session_metadata_claim;
pub use metadata::{create_or_read_session_metadata, SessionMetadataClaim};
pub mod interrupt;
mod observed;
pub use observed::{observed_activation_may_be_pending, ObservedEventSink, ObservedPrompt};
mod prompt_append;
mod steering;
mod surface_action;
pub use compaction_request::CompactSubmit;
pub use completion::completed_subagent_progress;
pub use steering::SteeredContentMismatch;
pub use steering::SteeringTargetEnded;
pub mod fixed_admission;
#[cfg(feature = "fault-injection")]
pub mod fixed_admission_faults;
pub use interrupt::{interrupt_session, InterruptOutcome, InterruptRequest};
#[cfg(test)]
mod cohort_layout_support;
#[cfg(test)]
mod lease_watchdog_tests;
#[cfg(test)]
mod replay_tests;

/// Generate a client-side message ID (UUID v4).
pub(crate) fn new_client_message_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// How often the client re-reads the session lease. Slower than the durable
/// completion check because a worker's death is not latency-sensitive and each
/// read is a NATS round trip on every in-flight turn.
const ORPHAN_CHECK_INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);

/// Consecutive lease reads with no holder before a turn is declared orphaned.
/// Seven reads leave 14s of slack for the 10s busy-activation NAK plus its 2s
/// jitter before a replacement worker can receive the activation.
const ORPHAN_MISSING_CHECKS: u32 = 7;

/// Grace a single point-in-time read gives a turn whose worker wrote to the
/// log but no longer holds its lease, before the read declares the worker
/// lost. The server-side check (`session/get`) samples the lease once, so it
/// cannot poll for absence the way the follower watchdog does; instead it
/// borrows the watchdog's whole missing-lease window
/// (`ORPHAN_CHECK_INTERVAL` × `ORPHAN_MISSING_CHECKS`) and ages it from the
/// worker's last durable log write, which is the last point-in-time evidence
/// the read has.
pub const WORKER_LOST_GRACE: std::time::Duration =
    std::time::Duration::from_secs(ORPHAN_CHECK_INTERVAL.as_secs() * ORPHAN_MISSING_CHECKS as u64);

/// Maximum time an admitted turn may wait for its first worker lease.
///
/// This is deliberately longer than the 30s lease TTL so slow worker startup
/// gets two full lease windows before the exposed run is failed.
pub(crate) const LEASE_ACQUISITION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(
    harnx_core::config_data::DEFAULT_NATS_LEASE_ACQUISITION_TIMEOUT_SECS,
);
const CONTROL_ACK_ATTEMPT_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(500);
const CONTROL_ACK_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(100);
const CONTROL_RECOVERY_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(crate::nats_lease::DEFAULT_LEASE_TTL.as_secs() + 10);

use crate::nats_lease::LeaseSighting;
use harnx_core::cid_url::SessionRef;

/// Lease-backed detector for a session whose worker disappeared without
/// writing a durable terminal entry.
///
/// The worker writes its assistant message (or its `Error` entry) before
/// releasing the session lease, so "lease gone, nothing in the log" means the
/// worker died — a panic, a kill, or a lost connection. The first observed
/// lease arms the post-start detector, and so does the marker of a lease that
/// was taken and lost between two reads. A session that is admitted but never
/// claimed is reported after the bounded acquisition budget; a lease that later
/// expires is reported after a short confirmation window.
pub struct SessionLeaseWatchdog {
    lease_config: crate::nats_lease::NatsLeaseConfig,
    /// Opened once and reused: `get_key_value` costs a `stream_info` round trip
    /// that the per-poll `get` does not.
    bucket: Option<async_nats::jetstream::kv::Store>,
    /// The lease key as last read, starting from before the turn's activation.
    /// `None` when that starting point is unknown: only a holder a read finds
    /// counts then.
    trail: Option<crate::nats_lease::LeaseTrail>,
    next_check: tokio::time::Instant,
    lease_acquisition_deadline: tokio::time::Instant,
    lease_acquisition_timeout: std::time::Duration,
    saw_lease: bool,
    missing_checks: u32,
    missing_checks_limit: u32,
}

/// Result of one lease-store observation, separated from watchdog policy so
/// transport handling and liveness decisions stay independently readable.
enum LeaseObservation {
    BucketUnavailable,
    ReadFailed(anyhow::Error),
    /// `holder_passed`: a worker held the lease since the last read, unseen.
    Absent {
        holder_passed: bool,
    },
    Present(String),
}

impl SessionLeaseWatchdog {
    pub fn new() -> Self {
        Self::with_orphan_timeout(None)
    }

    /// Observe a remote admission with the same initial-claim budget as a local follower.
    pub fn with_acquisition_timeout(timeout: std::time::Duration) -> Self {
        Self::with_timeouts(None, timeout)
    }

    fn with_orphan_timeout(orphan_timeout: Option<std::time::Duration>) -> Self {
        Self::with_timeouts(orphan_timeout, LEASE_ACQUISITION_TIMEOUT)
    }

    fn with_timeouts(
        orphan_timeout: Option<std::time::Duration>,
        lease_acquisition_timeout: std::time::Duration,
    ) -> Self {
        let missing_checks_limit = orphan_timeout.map_or(ORPHAN_MISSING_CHECKS, |timeout| {
            timeout
                .as_nanos()
                .div_ceil(ORPHAN_CHECK_INTERVAL.as_nanos())
                .clamp(1, u32::MAX as u128) as u32
        });
        let now = tokio::time::Instant::now();
        Self {
            lease_config: crate::nats_lease::NatsLeaseConfig::default(),
            bucket: None,
            trail: None,
            next_check: now + ORPHAN_CHECK_INTERVAL.min(lease_acquisition_timeout),
            lease_acquisition_deadline: now + lease_acquisition_timeout,
            lease_acquisition_timeout,
            saw_lease: false,
            missing_checks: 0,
            missing_checks_limit,
        }
    }

    /// Join a turn whose activation is already out. A worker that holds the
    /// lease now, or takes it and loses it before the first check, counts as
    /// having held it. Costs one read; the checks themselves cost what they
    /// did without it.
    pub async fn join_turn(mut self, jetstream: &jetstream::Context, session_id: &str) -> Self {
        let baseline =
            crate::nats_lease::LeaseBaseline::read(jetstream, &self.lease_config, session_id).await;
        self.saw_lease = baseline.trail.is_some_and(|trail| trail.is_held());
        self.start_from(baseline);
        self
    }

    /// Start from a baseline read before the turn's activation went out. A
    /// lease held then belongs to an earlier turn, so it doesn't count.
    fn start_from(&mut self, baseline: crate::nats_lease::LeaseBaseline) {
        self.bucket = baseline.bucket;
        self.trail = baseline.trail;
    }

    /// The failure message to end the turn with, or `None` to keep waiting.
    pub async fn check(
        &mut self,
        jetstream: &jetstream::Context,
        session_id: &str,
    ) -> Option<String> {
        let now = tokio::time::Instant::now();
        if now < self.next_check {
            return None;
        }
        self.next_check = now + ORPHAN_CHECK_INTERVAL;

        let observation = self.observe_lease(jetstream, session_id).await;
        self.apply_observation(observation, now, session_id)
    }

    async fn observe_lease(
        &mut self,
        jetstream: &jetstream::Context,
        session_id: &str,
    ) -> LeaseObservation {
        if self.bucket.is_none() {
            self.bucket = crate::nats_lease::open_lease_bucket(jetstream, &self.lease_config).await;
        }
        let Some(bucket) = self.bucket.as_ref() else {
            return LeaseObservation::BucketUnavailable;
        };

        let sighting =
            match crate::nats_lease::sight_lease(bucket, &self.lease_config, session_id).await {
                Ok(sighting) => sighting,
                Err(error) => return LeaseObservation::ReadFailed(error),
            };
        let holder_passed = self
            .trail
            .as_mut()
            .is_some_and(|trail| trail.holder_passed(&sighting));
        match sighting {
            LeaseSighting::Held { record, .. } => LeaseObservation::Present(record.worker_id),
            LeaseSighting::Free { .. } => LeaseObservation::Absent { holder_passed },
        }
    }

    fn apply_observation(
        &mut self,
        observation: LeaseObservation,
        now: tokio::time::Instant,
        session_id: &str,
    ) -> Option<String> {
        match observation {
            // A missing bucket is indistinguishable from "not started yet"
            // until the acquisition budget expires.
            LeaseObservation::BucketUnavailable => self.lease_acquisition_timeout(now),
            LeaseObservation::ReadFailed(error) => {
                // An unreadable lease says nothing about the worker.
                log::debug!("nats session: lease liveness check failed: {error:#}");
                self.missing_checks = 0;
                self.lease_acquisition_timeout(now)
            }
            LeaseObservation::Absent { holder_passed } => {
                if holder_passed {
                    log::debug!("nats session: {session_id} was held and lost between lease reads");
                    self.saw_lease = true;
                    self.missing_checks = 0;
                }
                self.handle_absent_lease(now)
            }
            LeaseObservation::Present(worker_id) => {
                log::trace!("nats session: {session_id} held by {worker_id}");
                self.saw_lease = true;
                self.missing_checks = 0;
                None
            }
        }
    }

    fn handle_absent_lease(&mut self, now: tokio::time::Instant) -> Option<String> {
        if !self.saw_lease {
            return self.lease_acquisition_timeout(now);
        }
        self.missing_checks += 1;
        if self.missing_checks < self.missing_checks_limit {
            return None;
        }
        Some(
            "The worker handling this session stopped without answering. \
             Check the worker log for the underlying failure."
                .to_string(),
        )
    }

    fn lease_acquisition_timeout(&self, now: tokio::time::Instant) -> Option<String> {
        (!self.saw_lease && now >= self.lease_acquisition_deadline).then(|| {
            metrics::counter!(harnx_metrics::ACTIVATION_CLAIM_DEADLINES_TOTAL).increment(1);
            format!(
                "No worker claimed this session within {} seconds after activation. \
                 Check that a worker is running and subscribed to this agent's cluster.",
                self.lease_acquisition_timeout.as_secs()
            )
        })
    }
}

impl Default for SessionLeaseWatchdog {
    fn default() -> Self {
        Self::new()
    }
}

/// Per-invocation settings for a NATS-backed turn.
///
/// Extensible struct for per-invocation parameters. Add future parameters here
/// rather than breaking the positional `run_turn` signature. Defaults impose no
/// token budget and use the standard post-acquisition orphan grace; the separate
/// lease-acquisition budget still bounds a run that no worker ever claims.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RunTurnOptions {
    pub token_budget: Option<u64>,
    /// Grace period after a previously observed worker lease disappears before
    /// the client reports an orphaned turn. `None` uses the interactive default.
    pub orphan_timeout: Option<std::time::Duration>,
    /// Frontend handles durable middleware permissions while following the same turn.
    /// Ignore their legacy HITL projection as a completion boundary.
    pub wait_for_interactions: bool,
}

/// Configuration for a NATS session.
#[derive(Clone)]
pub struct NatsSessionConfig {
    /// Cluster key (from AgentRef::Remote { cluster, ... }).
    pub cluster: String,
    /// Immutable identity and initial persisted values for a named or inline
    /// session. Existing sessions validate only the immutable agent source.
    pub initializer: SessionInitializer,
    /// Existing session ID to resume/attach (None = new session).
    pub session_id: Option<String>,
    /// Where turn activations are dispatched. History access remains tied only
    /// to `cluster` and `session_id`.
    pub activation_route: SessionActivationRoute,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RequestedSeqStatus {
    Pending,
    Covered,
}

/// Determine whether a durable request still needs worker execution.
///
/// This is shared by the client completion loop and targeted workers so turn
/// completion, failure, cancellation, and retraction semantics cannot drift.
pub(crate) fn requested_seq_status(
    entries: &[(u64, SessionLogEntry)],
    requested_seq: u64,
) -> Result<RequestedSeqStatus> {
    let effective = harnx_core::session_reconstruct::apply_log_mutations_nats(entries)?;
    Ok(requested_seq_status_with_effective(
        entries,
        &effective,
        requested_seq,
    ))
}

pub(crate) fn requested_seq_status_with_effective(
    entries: &[(u64, SessionLogEntry)],
    effective: &[(u64, SessionLogEntry)],
    requested_seq: u64,
) -> RequestedSeqStatus {
    requested_seq_status_metadata(entries, effective, requested_seq)
}

fn requested_seq_status_metadata<
    T: harnx_core::session_reconstruct::turn_metadata::ExecutionEntry,
>(
    entries: &[T],
    effective: &[T],
    requested_seq: u64,
) -> RequestedSeqStatus {
    if harnx_core::session_reconstruct::turn_metadata::covering_terminal(entries, requested_seq)
        .is_some()
    {
        return RequestedSeqStatus::Covered;
    }

    let requested_still_exists = effective.iter().any(|row| row.sequence() == requested_seq);
    if requested_still_exists {
        return RequestedSeqStatus::Pending;
    }

    if !harnx_core::session_reconstruct::turn_metadata::has_pending_execution(effective) {
        RequestedSeqStatus::Covered
    } else {
        RequestedSeqStatus::Pending
    }
}

/// Whether user rows that strict steering (issue #2774) appended into
/// `prompt_seq`'s invocation are still owed answers. Steered rows land past
/// the prompt's own terminator and continuation rounds answer them, so a
/// boundary or recovery observer must not treat the prompt as settled while
/// they remain. Log-only by design: a steered row can only exist before the
/// task settles and releases its context, so no admission metadata is needed.
///
/// The check runs on the effective log view (retractions applied) and skips
/// later copies of already-seen user rows: compaction re-logs kept rows under
/// their original ids, and a copy is history, never new work, so an ordinary
/// compacted conversation never looks outstanding. Coverage is
/// terminator-aware: a TurnEnd covers rows through its `through_seq`, and a
/// Cancel or Error that ends the invocation after the last covering TurnEnd
/// covers everything before it. Callers pass the live invocation's root
/// prompt; A2A admits no second invocation before the first task settles, so
/// rows of a later invocation cannot be misread as this one's outstanding work.
pub fn steered_rows_outstanding(
    entries: &[(u64, SessionLogEntry)],
    prompt_seq: u64,
) -> anyhow::Result<bool> {
    let effective = harnx_core::session_reconstruct::apply_log_mutations_nats(entries)?;
    Ok(observed::steered_rows_outstanding_metadata(
        entries, &effective, prompt_seq,
    ))
}

/// The furthest coverage of `prompt_seq`'s invocation on the raw log:
/// the largest `through_seq` among the TurnEnds proving the prompt
/// terminal, or the Cancel/Error that ended the invocation after the last
/// covering TurnEnd. Continuation rounds that answer steered rows extend
/// TurnEnd coverage past the prompt's own terminator; an abnormal terminator
/// ends the invocation, covering everything before it.
fn steered_covered_through<T: harnx_core::session_reconstruct::turn_metadata::TurnEntry>(
    entries: &[T],
    prompt_seq: u64,
) -> Option<u64> {
    steered_coverage_metadata(entries, prompt_seq).0
}

fn steered_coverage_metadata<T: harnx_core::session_reconstruct::turn_metadata::TurnEntry>(
    entries: &[T],
    prompt_seq: u64,
) -> (Option<u64>, Option<u64>) {
    use harnx_core::session_reconstruct::turn_metadata::TerminalKind;
    let mut through = None;
    let mut last_turn_end = None;
    let mut abnormal = None;
    for row in entries.iter().filter(|row| row.sequence() > prompt_seq) {
        let seq = row.sequence();
        match row.terminal_kind() {
            Some(TerminalKind::Finished { through_seq }) if through_seq >= prompt_seq => {
                through = Some(through.map_or(through_seq, |t: u64| t.max(through_seq)));
                last_turn_end = Some(last_turn_end.map_or(seq, |te: u64| te.max(seq)));
            }
            Some(TerminalKind::Cancel | TerminalKind::Error)
                if abnormal.is_none() && last_turn_end.is_none_or(|te| seq > te) =>
            {
                abnormal = Some(seq)
            }
            _ => {}
        }
    }
    (abnormal.or(through), abnormal.or(last_turn_end))
}

fn steered_terminal_metadata<T: harnx_core::session_reconstruct::turn_metadata::TurnEntry>(
    entries: &[T],
    prompt_seq: u64,
) -> Option<u64> {
    let first =
        harnx_core::session_reconstruct::turn_metadata::covering_terminal(entries, prompt_seq)?
            .sequence();
    let end = steered_coverage_metadata(entries, prompt_seq).1?;
    (end > first).then_some(end)
}

/// Seq of the terminator that ends `prompt_seq`'s invocation when strict
/// steering (issue #2774) extended it past the prompt's own first terminator:
/// the last covering TurnEnd, or the Cancel/Error that ended the invocation
/// after it. None when the first terminator is the whole story. Callers pass
/// the live invocation's root prompt, so a later invocation's terminators
/// cannot be misread (A2A admits no second invocation before the first task
/// settles).
pub fn steered_terminal_seq(entries: &[(u64, SessionLogEntry)], prompt_seq: u64) -> Option<u64> {
    steered_terminal_metadata(entries, prompt_seq)
}

/// First durable terminator of this prompt, never a later turn's terminal row.
///
/// Historical result extraction (extract_final_response, extract_turn_error,
/// turn_has_cancel) uses this upper bound to prevent later turns from
/// contaminating earlier invocation results. After invocation isolation was
/// introduced, completed child results must be recovered before applying an
/// expired deadline; scanning past the terminal would incorrectly surface
/// later-run outcomes.
pub(crate) fn invocation_terminal_seq(
    entries: &[(u64, SessionLogEntry)],
    prompt: u64,
) -> Option<u64> {
    let maintenance = entries.iter().find_map(|(seq, entry)| match entry {
        SessionLogEntry::CompactRequest { compaction_id, .. } if *seq == prompt => {
            Some(compaction_id)
        }
        _ => None,
    });
    entries.iter().find_map(|(seq, entry)| {
        (*seq > prompt
            && match entry {
                SessionLogEntry::TurnEnd { through_seq, .. } => {
                    maintenance.is_none() && *through_seq >= prompt
                }
                SessionLogEntry::Cancel { .. } | SessionLogEntry::Error { .. } => true,
                SessionLogEntry::CompactResult { compaction_id, .. } => {
                    maintenance == Some(compaction_id)
                }
                _ => false,
            })
        .then_some(*seq)
    })
}

/// Session driver.
///
/// Orchestrates the workflow: append user message, activate, stream events,
/// detect completion.
#[derive(Clone)]
pub struct NatsSession {
    admission_authority: Option<crate::nats_session_metadata::AdmissionAuthority>,
    admission_timeout: Option<u64>,
    admission_timeout_shorten_only: bool,
    admission_token_budget: Option<u64>,
    steering_admission: bool,
    // Set only on the private clone used by serve's observed admission API.
    observer_admission: Option<Arc<tokio::sync::Mutex<crate::nats_session_log::DurableObserver>>>,
    #[cfg(feature = "fault-injection")]
    fixed_admission_faults: Option<Arc<fixed_admission_faults::FixedAdmissionFaults>>,
    config: NatsSessionConfig,
    session_id: String,
    storage_key: String,
    jetstream: jetstream::Context,
    client: async_nats::Client,
    abort_signal: AbortSignal,
    metadata_store: SessionMetadataStore,
    attachment_replicas: usize,
    lease_acquisition_timeout: std::time::Duration,
    /// Session that invoked this one as a sub-agent child, if any.
    parent_session_id: Option<String>,
    parent_cancel: Option<tokio_util::sync::CancellationToken>,
    invocation_id: Option<String>,
}

/// Result of durably queueing one prompt for worker execution.
pub(crate) struct EnqueuedPrompt {
    pub session_id: String,
    pub user_msg_seq: u64,
}

/// Result of durably appending text that may still need worker activation.
pub struct DurableTextEnqueue {
    user_msg_seq: u64,
    activation_error: Option<anyhow::Error>,
}

impl DurableTextEnqueue {
    /// Sequence assigned to the durable user message.
    pub fn user_msg_seq(&self) -> u64 {
        self.user_msg_seq
    }

    /// Publication failure that left the durable message pending activation.
    pub fn activation_error(&self) -> Option<&anyhow::Error> {
        self.activation_error.as_ref()
    }

    /// Convert the outcome into the durable sequence or publication error.
    pub fn into_activation_result(self) -> Result<u64> {
        if let Some(error) = self.activation_error {
            return Err(error);
        }
        Ok(self.user_msg_seq)
    }
}

/// Initial and maximum intervals for
/// [`NatsSession::wait_admission_head_drain`]'s poll. The interval doubles up
/// to the cap so a long steered drain does not hammer the log forever.
const ADMISSION_HEAD_PROBE: std::time::Duration = std::time::Duration::from_millis(50);
const ADMISSION_HEAD_PROBE_CAP: std::time::Duration = std::time::Duration::from_millis(500);

#[derive(Clone)]
pub struct AppendedPrompt {
    user_msg_id: String,
    user_msg_seq: u64,
    execution_id: Option<String>,
    events: Option<Arc<tokio::sync::Mutex<Option<SessionEventStream>>>>,
    live: Option<crate::nats_event_sink::LiveEventState>,
    lease_baseline: crate::nats_lease::AdmissionBaseline,
}

impl AppendedPrompt {
    pub fn user_msg_id(&self) -> &str {
        &self.user_msg_id
    }

    pub fn user_msg_seq(&self) -> u64 {
        self.user_msg_seq
    }

    pub fn execution_id(&self) -> Option<&str> {
        self.execution_id.as_deref()
    }

    pub fn with_live_state(mut self, live: crate::nats_event_sink::LiveEventState) -> Self {
        self.live = Some(live);
        self
    }
}

impl std::fmt::Debug for AppendedPrompt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppendedPrompt")
            .field("user_msg_id", &self.user_msg_id)
            .field("execution_id", &self.execution_id)
            .finish_non_exhaustive()
    }
}

impl PartialEq for AppendedPrompt {
    fn eq(&self, other: &Self) -> bool {
        self.user_msg_id == other.user_msg_id && self.execution_id == other.execution_id
    }
}

impl Eq for AppendedPrompt {}

/// Resolved broker connections and replica settings for opening a session.
/// Bundled so session-opening constructors stay within a small parameter
/// set.
pub(crate) struct NatsSessionConnections {
    pub(crate) replicas: usize,
    pub(crate) client: async_nats::Client,
    pub(crate) jetstream: jetstream::Context,
    pub(crate) abort_signal: AbortSignal,
    pub(crate) lease_acquisition_timeout: std::time::Duration,
}

/// Enforce a resolved metadata claim: an existing record keeps its reserved
/// activity, and orphaned or vanished outcomes are inconsistencies a
/// caller cannot recover from.
async fn enforce_claim(
    metadata_store: &SessionMetadataStore,
    session_id: &str,
    claim: &SessionMetadataClaim,
) -> Result<()> {
    match claim {
        SessionMetadataClaim::Created(_) => {}
        SessionMetadataClaim::Existing(record) => {
            metadata_store
                .ensure_reserved_activity(&record.metadata.storage_key())
                .await?;
        }
        SessionMetadataClaim::Orphaned => anyhow::bail!(
            "session '{session_id}' has transcript entries but no canonical metadata; legacy or inconsistent sessions are not supported"
        ),
        SessionMetadataClaim::Vanished => {
            anyhow::bail!("session metadata creation race for '{session_id}' had no winner")
        }
    }
    Ok(())
}

/// The session id to open: the caller's explicit id, or a fresh short
/// reservation from the metadata store.
async fn resolved_session_id(
    config: &NatsSessionConfig,
    metadata_store: &SessionMetadataStore,
) -> Result<String> {
    match config.session_id.as_ref() {
        Some(id) if !id.trim().is_empty() => Ok(id.clone()),
        _ => Ok(crate::utils::session_name::reserve_short_session_id(
            metadata_store,
            &config.initializer,
        )
        .await?),
    }
}

/// Observers (`transcript` = `None`) probe the legacy stream's message count
/// instead of decoding the transcript.
async fn claim_metadata<F, Fut>(
    store: &SessionMetadataStore,
    transcript: Option<&NatsSessionLog>,
    session_id: &str,
    initializer: &SessionInitializer,
    prepare: F,
) -> Result<SessionMetadataClaim>
where
    F: FnOnce(SessionInitializer) -> Fut,
    Fut: std::future::Future<Output = Result<SessionInitializer>>,
{
    match transcript {
        Some(transcript) => {
            ensure_session_metadata_claim(store, transcript, session_id, initializer, prepare).await
        }
        None => {
            metadata::ensure_observed_metadata_claim(store, session_id, initializer, prepare).await
        }
    }
}

/// Explicit-ID callers can use an idle session as a tool caller, so its
/// transcript must exist before tools append progress to it.
async fn open_explicit_transcript(
    config: &NatsSessionConfig,
    metadata_transcript: NatsSessionLog,
    replicas: usize,
) -> Result<()> {
    if config
        .session_id
        .as_ref()
        .is_some_and(|id| !id.trim().is_empty())
    {
        metadata_transcript
            .with_replicas(replicas)
            .ensure_log_async()
            .await
            .context("failed to open session transcript after reserving metadata")?;
    }
    Ok(())
}

impl NatsSession {
    /// Create a new NATS session.
    ///
    /// Connects to the NATS cluster and generates/reuses a session ID.
    ///
    /// Session ID resolution:
    /// - If `config.session_id` is set and non-empty, uses that ID unchanged
    ///   (supports both short IDs and legacy UUID v7).
    /// - Otherwise, reserves a new short ID via `reserve_short_session_id`
    ///   against the canonical session metadata store.
    ///
    /// This function takes the NATS connection components directly to avoid
    /// Send issues with GlobalConfig's parking_lot lock guard across await points.
    /// Callers resolve defaults with `SessionInitializer::with_default_user_id`
    /// before calling this constructor; `from_global_config` does that automatically.
    pub async fn new(
        config: NatsSessionConfig,
        client: async_nats::Client,
        jetstream: jetstream::Context,
        abort_signal: AbortSignal,
    ) -> Result<Self> {
        Self::new_with_resolved_replicas(config, 1, client, jetstream, abort_signal).await
    }

    /// Get the SessionRef for this session (agent + local session id).
    /// Fails for a session created by an earlier release under an agent name
    /// or ID that `SessionRef` refuses; such a session can still be opened.
    pub fn session_ref(&self) -> Result<SessionRef> {
        self.config.initializer.session_ref(&self.session_id)
    }

    /// [`Self::new`] for a deployment whose session buckets and logs use
    /// `replicas` replicas. Public so a service outside the worker, such as
    /// harnx-review delivering submitted feedback, can append a prompt to an
    /// existing session the way the worker's own handoff dispatch does.
    pub async fn new_with_resolved_replicas(
        config: NatsSessionConfig,
        replicas: usize,
        client: async_nats::Client,
        jetstream: jetstream::Context,
        abort_signal: AbortSignal,
    ) -> Result<Self> {
        Self::new_with_resolved_options(
            config,
            replicas,
            client,
            jetstream,
            abort_signal,
            LEASE_ACQUISITION_TIMEOUT,
        )
        .await
    }

    pub(crate) async fn new_with_resolved_options(
        config: NatsSessionConfig,
        replicas: usize,
        client: async_nats::Client,
        jetstream: jetstream::Context,
        abort_signal: AbortSignal,
        lease_acquisition_timeout: std::time::Duration,
    ) -> Result<Self> {
        Ok(Self::new_with_resolved_options_claim(
            config,
            NatsSessionConnections {
                replicas,
                client,
                jetstream,
                abort_signal,
                lease_acquisition_timeout,
            },
        )
        .await?
        .0)
    }

    /// The claim-bearing variant of [`Self::new_with_resolved_options`]:
    /// returns whether this call created the canonical record or found an
    /// existing one, so a creation path can verify its own provenance instead
    /// of the collapsed `()` outcome.
    pub(crate) async fn new_with_resolved_options_claim(
        config: NatsSessionConfig,
        connections: NatsSessionConnections,
    ) -> Result<(Self, SessionMetadataClaim)> {
        Self::new_with_resolved_options_initializer(
            config,
            connections,
            |initializer| std::future::ready(Ok(initializer)),
            |_, _| Ok(()),
        )
        .await
    }

    /// Finalize creation state only after canonical existence checks. Existing
    /// sessions and race winners keep their metadata and skip preparation.
    /// Verify caller-specific creation claims before repairing activity or opening
    /// a creation-capable transcript, including winners recovered after errors.
    pub(crate) async fn new_with_resolved_options_initializer<F, Fut>(
        config: NatsSessionConfig,
        connections: NatsSessionConnections,
        prepare: F,
        verify_claim: impl FnOnce(&SessionMetadataClaim, &str) -> Result<()>,
    ) -> Result<(Self, SessionMetadataClaim)>
    where
        F: FnOnce(SessionInitializer) -> Fut,
        Fut: std::future::Future<Output = Result<SessionInitializer>>,
    {
        Self::new_with_claim_mode(config, connections, prepare, verify_claim, false).await
    }

    async fn new_with_claim_mode<F, Fut>(
        config: NatsSessionConfig,
        connections: NatsSessionConnections,
        prepare: F,
        verify_claim: impl FnOnce(&SessionMetadataClaim, &str) -> Result<()>,
        observed: bool,
    ) -> Result<(Self, SessionMetadataClaim)>
    where
        F: FnOnce(SessionInitializer) -> Fut,
        Fut: std::future::Future<Output = Result<SessionInitializer>>,
    {
        let NatsSessionConnections {
            replicas,
            client,
            jetstream,
            abort_signal,
            lease_acquisition_timeout,
        } = connections;
        let metadata_store = SessionMetadataStore::ensure(&jetstream, replicas)
            .await
            .context("failed to open canonical session metadata store")?;
        let session_id = resolved_session_id(&config, &metadata_store).await?;
        let metadata_transcript = NatsSessionLog::new(
            jetstream.clone(),
            config.initializer.session_key(&session_id),
        );
        let claim = claim_metadata(
            &metadata_store,
            (!observed).then_some(&metadata_transcript),
            &session_id,
            &config.initializer,
            prepare,
        )
        .await?;
        verify_claim(&claim, &session_id)?;
        enforce_claim(&metadata_store, &session_id, &claim).await?;

        open_explicit_transcript(&config, metadata_transcript, replicas).await?;

        Ok((
            Self {
                storage_key: config.initializer.session_key(&session_id),
                config,
                session_id,
                jetstream: jetstream.clone(),
                client,
                abort_signal,
                metadata_store,
                attachment_replicas: replicas,
                lease_acquisition_timeout,
                parent_session_id: None,
                parent_cancel: None,
                admission_authority: None,
                admission_timeout: None,
                admission_timeout_shorten_only: false,
                admission_token_budget: None,
                steering_admission: false,
                observer_admission: None,
                #[cfg(feature = "fault-injection")]
                fixed_admission_faults: None,
                invocation_id: None,
            },
            claim,
        ))
    }

    /// Convenience constructor that builds NATS connections from GlobalConfig.
    pub async fn from_global_config(
        config: NatsSessionConfig,
        global_config: &crate::config::GlobalConfig,
        abort_signal: AbortSignal,
    ) -> Result<Self> {
        Box::pin(Self::from_global_config_mode(
            config,
            global_config,
            abort_signal,
            false,
        ))
        .await
    }

    /// Serve-only open: metadata existence probes never load transcript payloads.
    pub async fn from_global_config_observed(
        config: NatsSessionConfig,
        global_config: &crate::config::GlobalConfig,
        abort_signal: AbortSignal,
    ) -> Result<Self> {
        Box::pin(Self::from_global_config_mode(
            config,
            global_config,
            abort_signal,
            true,
        ))
        .await
    }

    // qual:allow(iosp) — Frontend mode selects claim policy before shared configuration construction; preserving one sequence avoids diverging CLI and serve defaults.
    async fn from_global_config_mode(
        mut config: NatsSessionConfig,
        global_config: &crate::config::GlobalConfig,
        abort_signal: AbortSignal,
        observed: bool,
    ) -> Result<Self> {
        let cluster = config.cluster.clone();
        let config_snapshot = global_config.read().clone();
        let (server, client) = config_snapshot
            .resolve_nats_connection(&cluster, Some(&abort_signal))
            .await
            .context("failed to connect to NATS cluster")?;
        let attachment_replicas = server.resolved_replicas();
        config.initializer = config
            .initializer
            .with_default_user_id(config_snapshot.default_user_id(Some(&server)));
        let lease_acquisition_timeout =
            std::time::Duration::from_secs(config_snapshot.nats_lease_acquisition_timeout_secs);
        let jetstream = async_nats::jetstream::new(client.clone());

        let nats_session = Self::new_with_claim_mode(
            config,
            NatsSessionConnections {
                replicas: attachment_replicas,
                client,
                jetstream,
                abort_signal,
                lease_acquisition_timeout,
            },
            |initializer| std::future::ready(Ok(initializer)),
            |_, _| Ok(()),
            observed,
        )
        .await?
        .0;

        // Front-end dot commands mutate the active Config session synchronously.
        // Give that in-memory session a metadata-capable sink so `.model`,
        // `.set`, and title changes commit through CAS before local state moves.
        let backend = crate::nats_worker::NatsSessionLogBackend::new(
            nats_session.jetstream.clone(),
            nats_session.storage_key.clone(),
            nats_session.attachment_replicas,
        )
        .with_metadata_store(Some(nats_session.metadata_store.clone()));
        let sink = Arc::new(backend) as Arc<dyn crate::config::session::SessionAppendSink>;
        if let Some(active_session) = global_config.write().session.as_mut() {
            if active_session.storage_key() == nats_session.storage_key {
                active_session.runtime = Some(Arc::new(sink));
            }
        }

        Ok(nats_session)
    }

    pub(crate) fn with_parent_cancel(
        mut self,
        cancel: tokio_util::sync::CancellationToken,
    ) -> Self {
        self.parent_cancel = Some(cancel);
        self
    }

    async fn check_parent_work(&self, _boundary: &str) -> Result<()> {
        anyhow::ensure!(
            !self
                .parent_cancel
                .as_ref()
                .is_some_and(|cancel| cancel.is_cancelled()),
            "sub-agent tool call aborted"
        );
        Ok(())
    }

    /// Get the session ID.
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Key shared by transcript, metadata, control, and recovery protocols.
    pub fn storage_key(&self) -> &str {
        &self.storage_key
    }

    /// Start a session-scoped confirmation route for this NATS connection.
    /// Direct turns and queued continuation turns both use the route's subject.
    /// Dropping or shutting down the route denies any pending request.
    pub async fn tool_confirmation_route(
        &self,
        handler: Arc<crate::nats_tool_confirmation::ToolConfirmationHandler>,
    ) -> Result<crate::nats_tool_confirmation::ToolConfirmationRoute> {
        crate::nats_tool_confirmation::ToolConfirmationRoute::start(self.client.clone(), handler)
            .await
    }

    /// Start a route that can defer middleware callbacks to durable interaction acceptance.
    /// `None` from the handler defers; legacy approve/deny replies remain boolean on the wire.
    pub async fn tool_confirmation_route_with_defer(
        &self,
        handler: Arc<crate::nats_tool_confirmation::DeferredToolConfirmationHandler>,
    ) -> Result<crate::nats_tool_confirmation::ToolConfirmationRoute> {
        crate::nats_tool_confirmation::ToolConfirmationRoute::start_with_defer(
            self.client.clone(),
            handler,
        )
        .await
    }
    pub(crate) fn jetstream(&self) -> &jetstream::Context {
        &self.jetstream
    }

    /// Resolved replica count for this session's cluster. Callers that create a
    /// transcript stream (rather than only reading an existing one) must pass
    /// this so the stream is created at the configured replica count.
    pub(crate) fn attachment_replicas(&self) -> usize {
        self.attachment_replicas
    }

    pub fn metadata_store(&self) -> &SessionMetadataStore {
        &self.metadata_store
    }

    /// Explicit frontend grant. Internal tools must use inherited context instead.
    pub fn with_external_admission(mut self) -> Self {
        self.admission_authority =
            Some(crate::nats_session_metadata::AdmissionAuthority::External {
                admitted_at: chrono::Utc::now(),
            });
        self
    }

    /// Inherited run context. Admission here stays reserve-only: steering is
    /// an explicit per-caller opt-in via `with_steering_admission()`, never
    /// enabled inside this builder. Turning it on here would silently let
    /// handoff (`nats_worker/agent_loop/mod.rs`), macro continuation
    /// (`commands.rs`) and inherited web handoff
    /// (`harnx-serve/src/session_actor/cancellation.rs`) join a session's
    /// active turn, which they must not (issue #2672, plan decision D6a).
    pub fn with_inherited_admission(
        mut self,
        parent: crate::nats_session_metadata::RunLimitsRecord,
        invocation_id: String,
        admitted_at: chrono::DateTime<chrono::Utc>,
        edge: crate::nats_session_metadata::InvocationEdgeKind,
        timeout_secs: Option<u64>,
    ) -> Self {
        self.admission_authority = Some(
            crate::nats_session_metadata::AdmissionAuthority::Inherited {
                detached: false,
                parent,
                edge,
                admitted_at,
            },
        );
        self.invocation_id = Some(invocation_id);
        self.with_admission_timeout(timeout_secs)
    }

    /// Detach inherited work from parent interruption without changing its limits.
    pub(crate) fn with_detached_admission(mut self) -> Self {
        if let Some(crate::nats_session_metadata::AdmissionAuthority::Inherited {
            detached, ..
        }) = self.admission_authority.as_mut()
        {
            *detached = true;
        }
        self
    }

    /// Interactive text submitted by a trusted frontend joins active work.
    /// The sub-agent toolset's `session_prompt` builder also opts in, so an
    /// inherited caller can join a busy child's turn (issue #2672); other
    /// inherited callers keep the reserve-only path.
    pub fn with_steering_admission(mut self) -> Self {
        self.steering_admission = true;
        self
    }

    /// Stable identity allocated once by an admission adapter, retained across
    /// retries and automatic stop callbacks. This grants no execution authority.
    pub fn with_admission_id(mut self, id: String) -> Self {
        self.invocation_id = Some(id);
        self
    }

    /// Replaces the target agent's run limit for this admission, longer or shorter.
    pub fn with_admission_timeout(mut self, timeout_secs: Option<u64>) -> Self {
        self.admission_timeout = timeout_secs;
        self.admission_timeout_shorten_only = false;
        self
    }

    /// Like [`Self::with_admission_timeout`], for a caller that may only shorten
    /// the target agent's run limit. The worker compares the two, so this holds
    /// even when the caller's process has no configuration for the agent.
    pub fn with_shorten_only_admission_timeout(mut self, timeout_secs: Option<u64>) -> Self {
        self.admission_timeout = timeout_secs;
        self.admission_timeout_shorten_only = true;
        self
    }

    /// Every admission path builds its intent here so none drops a limit setting.
    fn admission_intent(
        &self,
        authority: &crate::nats_session_metadata::AdmissionAuthority,
        invocation_id: String,
    ) -> crate::nats_session_metadata::InvocationAdmission {
        let mut intent = crate::nats_session_metadata::InvocationAdmission::new(
            authority,
            invocation_id,
            self.admission_timeout,
            self.admission_token_budget,
        );
        intent.timeout_shorten_only =
            self.admission_timeout_shorten_only && self.admission_timeout.is_some();
        intent
    }

    /// Caller-supplied message ids must not use the reserved runtime-note and
    /// timing-notice prefixes. Checked before any existing-row lookup: a
    /// reserved id can legitimately name a durable runtime-note row, and
    /// returning that row would let a caller claim runtime context as its own
    /// admitted prompt (issue #2493).
    fn ensure_unreserved_admission_id(user_msg_id: &str) -> Result<()> {
        anyhow::ensure!(
            !harnx_core::runtime_note::is_reserved_message_id(user_msg_id),
            "caller-supplied admission id is reserved: {user_msg_id}"
        );
        Ok(())
    }

    async fn admit_prompt(
        &self,
        user_msg_id: &str,
        steering: bool,
        content: Option<&MessageContent>,
    ) -> Result<String> {
        // Reserved structured ids (runtime notes, timing notices) mark
        // non-executable rows in the session log. A prompt admitted under one
        // would be silently skipped by every executable-prompt check, so
        // reject them here. Compaction re-logs kept rows verbatim through the
        // session log, not through admission, so copies keep their ids.
        Self::ensure_unreserved_admission_id(user_msg_id)?;
        if let Some(saved) = self
            .metadata_store
            .prompt_admission(&self.storage_key, user_msg_id)
            .await?
        {
            let prompt = steering::ReplayedPrompt {
                id: user_msg_id,
                steering,
                content,
            };
            return self.replay_prompt_admission(prompt, &saved).await;
        }
        let authority = self.admission_authority.as_ref().context(
            "execution admission requires explicit frontend authority or inherited run context",
        )?;
        let history = Box::pin(self.load_admission_read()).await?;
        let view = history.view();
        anyhow::ensure!(
            !view.closed(user_msg_id, user_msg_id),
            "fixed admission closed without prompt; cannot replay through ordinary admission"
        );
        // Steering joins the active turn instead of reserving a new
        // invocation. Trusted frontends (External) always opted in; inherited
        // callers join too, but only when their session builder opted in via
        // `with_steering_admission` (issue #2672). Everyone else still falls
        // through to `reserve_admission`, which refuses a busy session.
        if steering {
            if let Some(invocation) = self
                .steering_join_invocation_view(user_msg_id, view)
                .await?
            {
                return Ok(invocation);
            }
        }
        let mut intent = self.admission_intent(authority, user_msg_id.to_owned());
        intent.parent_storage_key = self.parent_session_id.clone();
        intent.prompt_content = content.cloned();
        let saved = self
            .metadata_store
            .reserve_admission_view(&self.storage_key, &intent, view)
            .await?;
        self.metadata_store
            .bind_prompt_admission(&self.storage_key, user_msg_id, saved.invocation_id.as_str())
            .await?;
        Ok(saved.invocation_id.as_str().to_owned())
    }

    async fn append_user_content(&self, content: MessageContent) -> Result<AppendedPrompt> {
        self.append_user_content_inner(content, steering::SteeringAttempt::default())
            .await
    }

    async fn append_user_content_inner(
        &self,
        content: MessageContent,
        attempt: steering::SteeringAttempt,
    ) -> Result<AppendedPrompt> {
        self.check_parent_work("child-prompt-admission").await?;
        if let Some(prompt) = self.replayed_invocation_prompt().await? {
            return Ok(prompt);
        }
        let user_msg_id = self
            .invocation_id
            .clone()
            .unwrap_or_else(new_client_message_id);
        match self
            .deliver_admitted_content(&content, user_msg_id.clone(), &attempt)
            .await
        {
            Ok(prompt) => Ok(prompt),
            Err(error) => {
                self.recover_late_steering(error, &content, user_msg_id)
                    .await
            }
        }
    }

    /// The committed row under this session's invocation id: a sub-agent
    /// retry replays it as-is instead of re-admitting.
    async fn replayed_invocation_prompt(&self) -> Result<Option<AppendedPrompt>> {
        match &self.invocation_id {
            Some(invocation) => self.existing_prompt_with_message_id(invocation).await,
            None => Ok(None),
        }
    }

    /// A fresh steering join binds the live head, but that turn can end before
    /// the message is appended; the append backstop then refuses with the
    /// typed late-steering error (CodeRabbit O1). The SAME recovery a
    /// same-id retry uses runs here: re-run admission once, which re-proves
    /// the turn terminal and the message absent, then joins the new live
    /// head or reserves this prompt and delivers once. Every other error,
    /// and callers that did not opt into steering, keep today's propagation.
    async fn recover_late_steering(
        &self,
        error: anyhow::Error,
        content: &MessageContent,
        user_msg_id: String,
    ) -> Result<AppendedPrompt> {
        if !self.steering_admission
            || error
                .downcast_ref::<prompt_append::LateSteeringRefusal>()
                .is_none()
        {
            return Err(error);
        }
        // A competing retry may have delivered this prompt's row while the
        // first attempt raced the turn's end (CodeRabbit B): replay the
        // committed receipt instead of re-delivering into the same refusal —
        // the caller would otherwise see an error for a prompt that already
        // completed.
        if let Some(prompt) = self.existing_prompt_with_message_id(&user_msg_id).await? {
            return Ok(prompt);
        }
        self.deliver_admitted_content(content, user_msg_id, &steering::SteeringAttempt::default())
            .await
    }

    /// One admission-then-append pass: admit (which may join the live head),
    /// then append under the current binding.
    async fn deliver_admitted_content(
        &self,
        content: &MessageContent,
        user_msg_id: String,
        _attempt: &steering::SteeringAttempt,
    ) -> Result<AppendedPrompt> {
        self.admit_prompt(&user_msg_id, self.steering_admission, Some(content))
            .await?;
        #[cfg(test)]
        self.inject_steering_fault(user_msg_id.as_str(), _attempt.fault)
            .await?;
        let admitted = self
            .metadata_store
            .prompt_admission(&self.storage_key, &user_msg_id)
            .await?
            .context("prompt admission missing after reservation")?;
        let content = if admitted.invocation_id.as_str() == user_msg_id {
            admitted
                .prompt_content
                .clone()
                .context("prompt admission has no original content")?
        } else {
            content.clone()
        };
        self.append_user_content_unchecked(content, user_msg_id)
            .await
    }

    async fn append_user_content_with_id(
        &self,
        content: MessageContent,
        user_msg_id: String,
    ) -> Result<AppendedPrompt> {
        self.check_parent_work("child-prompt-admission").await?;
        // Reserved ids are rejected before the existing-row lookup so a
        // submission cannot claim a durable runtime-note row as its prompt.
        Self::ensure_unreserved_admission_id(&user_msg_id)?;
        if let Some(prompt) = self.existing_prompt_with_message_id(&user_msg_id).await? {
            return Ok(prompt);
        }
        self.admit_prompt(&user_msg_id, true, Some(&content))
            .await?;
        self.append_user_content_unchecked(content, user_msg_id)
            .await
    }

    async fn append_user_content_unchecked(
        &self,
        content: MessageContent,
        user_msg_id: String,
    ) -> Result<AppendedPrompt> {
        self.append_user_content_entry(content, user_msg_id, false)
            .await
    }

    /// Append one admitted user row. `steered` marks a steering row that is
    /// bound to a fixed-admission invocation's live turn (A2A, issue #2774);
    /// the invocation's own fixed prompt row still requires the fixed-ticket
    /// append path.
    async fn append_user_content_entry(
        &self,
        content: MessageContent,
        user_msg_id: String,
        steered: bool,
    ) -> Result<AppendedPrompt> {
        let log = NatsSessionLog::new_with_replicas(
            self.jetstream.clone(),
            self.storage_key.clone(),
            self.attachment_replicas,
        );
        let user_entry = SessionLogEntry::Message {
            id: Some(user_msg_id.clone()),
            role: MessageRole::User,
            content,
            timestamp: None,
            fence_token: None,
        };
        let user_msg_seq = self
            .append_prompt_entry(&log, &user_entry, &user_msg_id, steered)
            .await
            .context("failed to append user message to session log")?;

        log::info!(
            "nats session: appended user message session_id={} storage_key={} len={}",
            self.session_id,
            self.storage_key,
            serde_json::to_string(&user_entry).map_or(0, |entry| entry.len())
        );
        Ok(AppendedPrompt {
            execution_id: self
                .metadata_store
                .prompt_admission(&self.storage_key, &user_msg_id)
                .await?
                .map(|admission| admission.invocation_id.as_str().to_owned()),
            user_msg_id,
            user_msg_seq,
            events: None,
            live: None,
            lease_baseline: Default::default(),
        })
    }

    /// Find an already committed prompt by its stable append id. Sub-agent
    /// invocation retries and frontend confirmation retries share this path.
    /// The receipt carries the row's admitted invocation from the prompt
    /// binding (CodeRabbit O2): a boundary-follow replay needs that identity.
    /// The binding read is async, so the row is found first and the binding is
    /// read after it.
    async fn existing_prompt_with_message_id(
        &self,
        message_id: &str,
    ) -> Result<Option<AppendedPrompt>> {
        if self.observer_admission.is_some() {
            return self.existing_observer_prompt(message_id).await;
        }
        let entries = self.load_durable_entries().await?;
        let user_msg_seq = entries.iter().find_map(|(seq, entry)| match entry {
            SessionLogEntry::Message {
                id: Some(id), role, ..
            } if role.is_user() && id == message_id => Some(*seq),
            _ => None,
        });
        let Some(user_msg_seq) = user_msg_seq else {
            return Ok(None);
        };
        let execution_id = self
            .metadata_store
            .prompt_admission(&self.storage_key, message_id)
            .await?
            .map(|admission| admission.invocation_id.as_str().to_owned());
        Ok(Some(AppendedPrompt {
            execution_id,
            user_msg_id: message_id.into(),
            user_msg_seq,
            events: None,
            live: None,
            lease_baseline: Default::default(),
        }))
    }

    /// Replay variant for coordinated steering (A2A, issue #2774): the
    /// committed row replays only when its content matches this attempt's
    /// content. The frontend's changed-parts check is its dedupe mapping,
    /// which is written after the row and can be missing after a failed
    /// write or a crash; without this comparison a changed retry under the
    /// same id would be answered with — and dedupe-recorded against — a row
    /// the caller never sent.
    async fn existing_prompt_matching_content(
        &self,
        message_id: &str,
        content: &harnx_core::message::MessageContent,
    ) -> Result<Option<AppendedPrompt>> {
        let entries = self.load_durable_entries().await?;
        let committed = entries.iter().find_map(|(_, entry)| match entry {
            SessionLogEntry::Message {
                id: Some(id),
                role,
                content,
                ..
            } if role.is_user() && id == message_id => Some(content.clone()),
            _ => None,
        });
        match committed {
            None => Ok(None),
            Some(committed) if committed != *content => {
                Err(steering::SteeredContentMismatch.into())
            }
            Some(_) => self.existing_prompt_with_message_id(message_id).await,
        }
    }

    /// Recover a completed invocation before applying its original deadline.
    /// A replay retains its admission ID; never read a later prompt's answer.
    pub(crate) async fn completed_invocation_turn(&self) -> Result<Option<NatsTurnResult>> {
        let Some(invocation) = &self.invocation_id else {
            return Ok(None);
        };
        let Some(prompt) = self.existing_prompt_with_message_id(invocation).await? else {
            return Ok(None);
        };
        let entries = self.load_durable_entries().await?;
        let effective = harnx_core::session_reconstruct::apply_log_mutations_nats(&entries)?;
        if !Self::is_turn_completion_visible(&entries, Some(&effective), prompt.user_msg_seq) {
            return Ok(None);
        }
        let (response, error) = Self::extract_turn_outcome(&entries, prompt.user_msg_seq);
        Ok(Some(NatsTurnResult {
            response,
            error,
            session_id: self.session_id.clone(),
            user_msg_id: prompt.user_msg_id,
            user_msg_seq: prompt.user_msg_seq,
            was_cancelled: self.abort_signal.aborted(),
        }))
    }

    /// The lease key as it stands before an activation, for the watchdog of
    /// whoever follows the turn. Read it before publishing: a worker can take
    /// the lease as soon as the activation is out.
    async fn lease_baseline(&self) -> crate::nats_lease::LeaseBaseline {
        crate::nats_lease::LeaseBaseline::read(
            &self.jetstream,
            &crate::nats_lease::NatsLeaseConfig::default(),
            &self.storage_key,
        )
        .await
    }

    /// The baseline admission left for the prompt's first follower, or a new
    /// one for the activation a later follower publishes.
    async fn follower_baseline(
        &self,
        admitted: &crate::nats_lease::AdmissionBaseline,
    ) -> crate::nats_lease::LeaseBaseline {
        match admitted.take() {
            Some(baseline) => baseline,
            None => self.lease_baseline().await,
        }
    }

    /// The watchdog for a turn this session activates after `baseline`.
    fn lease_watchdog(
        &self,
        options: &RunTurnOptions,
        baseline: crate::nats_lease::LeaseBaseline,
    ) -> SessionLeaseWatchdog {
        let mut watchdog = SessionLeaseWatchdog::with_timeouts(
            options.orphan_timeout,
            self.lease_acquisition_timeout,
        );
        watchdog.start_from(baseline);
        watchdog
    }

    async fn publish_activation(
        &self,
        user_msg_seq: u64,
        tool_confirmation_subject: Option<&str>,
        token_budget: Option<u64>,
    ) -> Result<()> {
        self.check_parent_work("child-activation").await?;
        self.publish_control_activation(user_msg_seq, tool_confirmation_subject, token_budget)
            .await
    }

    async fn publish_control_activation(
        &self,
        user_msg_seq: u64,
        tool_confirmation_subject: Option<&str>,
        token_budget: Option<u64>,
    ) -> Result<()> {
        match &self.config.activation_route {
            SessionActivationRoute::ClusterShared => {
                let activation = SessionActivate::new(&self.storage_key)
                    .with_requested_seq(user_msg_seq)
                    .with_agent_name(self.config.initializer.agent_name())
                    .with_tool_confirmation_subject(tool_confirmation_subject)
                    .with_token_budget(token_budget);
                publish_session_activate(
                    &self.jetstream,
                    &self.config.cluster,
                    &activation,
                    self.attachment_replicas,
                )
                .await
                .context("failed to publish session activation")?;
            }
            SessionActivationRoute::WorkerTargeted {
                session_scope,
                worker_id,
            } => {
                let activation =
                    SessionActivate::targeted(&self.storage_key, user_msg_seq, worker_id)
                        .with_agent_name(self.config.initializer.agent_name())
                        .with_tool_confirmation_subject(tool_confirmation_subject)
                        .with_token_budget(token_budget);
                publish_targeted_session_activate(
                    &self.jetstream,
                    LocalWorkerTarget::new(session_scope, worker_id)?,
                    &activation,
                )
                .await
                .context("failed to publish targeted session activation")?;
            }
        }

        log::info!(
            "nats session: published activation session_id={} storage_key={} cluster={}",
            self.session_id,
            self.storage_key,
            self.config.cluster
        );
        Ok(())
    }

    /// Durably append a prompt and publish the matching worker activation
    /// without waiting for the target turn to finish.
    pub(crate) async fn enqueue(&self, user_message: &str) -> Result<EnqueuedPrompt> {
        let user_msg_seq = self
            .enqueue_text(user_message)
            .await?
            .into_activation_result()?;
        Ok(EnqueuedPrompt {
            session_id: self.session_id.clone(),
            user_msg_seq,
        })
    }

    /// Durably queue text for the active session without waiting for its turn
    /// to finish. A running worker can inject it at the next tool-round seam;
    /// the activation also guarantees delivery if the current turn wins the
    /// race and becomes idle first. Once the append succeeds, the returned
    /// sequence remains authoritative even if activation publication fails;
    /// callers must retry activation instead of appending the text again.
    pub async fn enqueue_text(&self, user_message: &str) -> Result<DurableTextEnqueue> {
        self.enqueue_text_with_confirmation_subject(user_message, None, None)
            .await
    }

    /// Queue text using a live frontend's confirmation route. The same route is
    /// published on the queued activation so a worker draining this continuation
    /// can ask that frontend instead of falling back to its terminal.
    pub async fn enqueue_text_with_tool_confirmation(
        &self,
        user_message: &str,
        route: &crate::nats_tool_confirmation::ToolConfirmationRoute,
    ) -> Result<DurableTextEnqueue> {
        self.enqueue_text_with_confirmation_subject(user_message, Some(route.subject()), None)
            .await
    }

    /// Queue confirmation-modal text with a caller-owned stable submission id.
    /// The id is both the session-log message id and JetStream dedup id, so a
    /// retry after an unknown publish outcome finds the committed append.
    pub async fn enqueue_text_with_tool_confirmation_id(
        &self,
        user_message: &str,
        route: &crate::nats_tool_confirmation::ToolConfirmationRoute,
        submission_id: &str,
    ) -> Result<DurableTextEnqueue> {
        self.enqueue_text_with_confirmation_subject(
            user_message,
            Some(route.subject()),
            Some(submission_id),
        )
        .await
    }

    /// Queue a composed input, such as text with attachments, into the active
    /// session the same way [`Self::enqueue_text_with_tool_confirmation`]
    /// queues plain text. Attachments are externalized to the session's
    /// object store before the append, so the durable row carries `cid:`
    /// references rather than inline bytes. As with text, the returned
    /// sequence is authoritative once the append succeeds: on an activation
    /// error, retry activation only.
    pub async fn enqueue_input_with_tool_confirmation(
        &self,
        input: &crate::config::Input,
        route: &crate::nats_tool_confirmation::ToolConfirmationRoute,
    ) -> Result<DurableTextEnqueue> {
        let mut content = input.message_content();
        crate::nats_attachments::externalize_message_attachments(
            crate::nats_attachments::AttachmentLocation::new(
                &self.jetstream,
                self.attachment_replicas,
                &self.session_ref()?,
            ),
            &mut content,
            None,
        )
        .await?;
        self.enqueue_content_with_confirmation_subject(content, Some(route.subject()), None)
            .await
    }

    async fn enqueue_text_with_confirmation_subject(
        &self,
        user_message: &str,
        confirmation_subject: Option<&str>,
        submission_id: Option<&str>,
    ) -> Result<DurableTextEnqueue> {
        self.enqueue_content_with_confirmation_subject(
            MessageContent::Text(user_message.to_string()),
            confirmation_subject,
            submission_id,
        )
        .await
    }

    // qual:allow(iosp) — Moved unchanged from the text-only enqueue: pick the append path for the caller's id, then publish activation separately so an activation failure never re-appends.
    async fn enqueue_content_with_confirmation_subject(
        &self,
        content: MessageContent,
        confirmation_subject: Option<&str>,
        submission_id: Option<&str>,
    ) -> Result<DurableTextEnqueue> {
        let appended = if let Some(submission_id) = submission_id {
            self.append_user_content_with_id(content, submission_id.to_string())
                .await?
        } else if self.invocation_id.is_some() {
            self.append_user_content(content).await?
        } else {
            self.append_user_content_with_id(content, new_client_message_id())
                .await?
        };
        let activation_error = self
            .publish_activation(appended.user_msg_seq, confirmation_subject, None)
            .await
            .err();
        Ok(DurableTextEnqueue {
            user_msg_seq: appended.user_msg_seq,
            activation_error,
        })
    }

    /// Re-publish activation for an existing pending durable turn without
    /// appending another user message. This lets a newly attached frontend
    /// recover a session whose previous worker disappeared after the prompt
    /// was already stored.
    pub async fn activate_pending_turn(&self) -> Result<Option<u64>> {
        self.activate_pending_turn_with_confirmation_subject(None)
            .await
    }

    /// Re-activate pending work using a live frontend confirmation route.
    pub async fn activate_pending_turn_with_tool_confirmation(
        &self,
        route: &crate::nats_tool_confirmation::ToolConfirmationRoute,
    ) -> Result<Option<u64>> {
        self.activate_pending_turn_with_confirmation_subject(Some(route.subject()))
            .await
    }

    async fn activate_pending_turn_with_confirmation_subject(
        &self,
        confirmation_subject: Option<&str>,
    ) -> Result<Option<u64>> {
        let log = NatsSessionLog::new_with_replicas(
            self.jetstream.clone(),
            self.storage_key.clone(),
            self.attachment_replicas,
        );
        let entries = log
            .load_events_latest_async()
            .await
            .context("failed to inspect pending session before activation")?;
        let Some(user_msg_seq) = harnx_core::session_reconstruct::pending_prompt_seq(&entries)
        else {
            return Ok(None);
        };
        self.publish_activation(user_msg_seq, confirmation_subject, None)
            .await?;
        Ok(Some(user_msg_seq))
    }

    /// Run a turn: append user message, activate worker, stream events until completion.
    ///
    /// This is the main entry point for all frontends (CLI and TUI).
    ///
    /// # Arguments
    /// * `user_message` - The user's prompt text.
    /// * `event_sink` - Event sink to render events (AgentEventSink impl).
    /// * `pending_cancel` - Optional channel to receive cancel requests.
    ///
    /// # Returns
    /// The final assistant response text (if any), plus the sequence number of the
    /// appended user message (for retract/edit), or an error.
    pub async fn run_turn(
        &self,
        user_message: &str,
        event_sink: Arc<dyn AgentEventSink>,
        pending_cancel: Option<tokio::sync::mpsc::Receiver<()>>,
    ) -> Result<NatsTurnResult> {
        self.run_turn_with_options(
            user_message,
            event_sink,
            pending_cancel,
            RunTurnOptions::default(),
        )
        .await
    }

    /// Run a text turn with per-invocation settings.
    pub async fn run_turn_with_options(
        &self,
        user_message: &str,
        event_sink: Arc<dyn AgentEventSink>,
        pending_cancel: Option<tokio::sync::mpsc::Receiver<()>>,
        options: RunTurnOptions,
    ) -> Result<NatsTurnResult> {
        self.run_turn_content(
            MessageContent::Text(user_message.to_string()),
            event_sink,
            pending_cancel,
            None,
            options,
        )
        .await
    }

    /// Run an already-composed turn with per-invocation settings.
    pub async fn run_turn_content_with_options(
        &self,
        content: MessageContent,
        event_sink: Arc<dyn AgentEventSink>,
        pending_cancel: Option<tokio::sync::mpsc::Receiver<()>>,
        options: RunTurnOptions,
    ) -> Result<NatsTurnResult> {
        self.run_turn_content(content, event_sink, pending_cancel, None, options)
            .await
    }
    /// Run a turn from an already-composed input. Inline and local attachment
    /// references are uploaded to JetStream before the user message is logged.
    pub async fn run_turn_input(
        &self,
        input: &crate::config::Input,
        source_dir: Option<&std::path::Path>,
        event_sink: Arc<dyn AgentEventSink>,
        pending_cancel: Option<tokio::sync::mpsc::Receiver<()>>,
    ) -> Result<NatsTurnResult> {
        let mut content = input.message_content();
        crate::nats_attachments::externalize_message_attachments(
            crate::nats_attachments::AttachmentLocation::new(
                &self.jetstream,
                self.attachment_replicas,
                &self.session_ref()?,
            ),
            &mut content,
            source_dir,
        )
        .await?;
        self.run_turn_content(
            content,
            event_sink,
            pending_cancel,
            None,
            RunTurnOptions::default(),
        )
        .await
    }

    /// Admit and durably append a composed prompt before acknowledging it to a
    /// caller. Publication failure remains recoverable through the returned ID.
    // qual:api — Materialized admission remains public for CLI and external runtime callers.
    pub async fn admit_input(
        &self,
        input: &crate::config::Input,
        source_dir: Option<&std::path::Path>,
    ) -> Result<AppendedPrompt> {
        self.admit_input_routed(input, source_dir, None).await
    }

    pub async fn admit_input_with_tool_confirmation_route(
        &self,
        input: &crate::config::Input,
        route: &crate::nats_tool_confirmation::ToolConfirmationRoute,
    ) -> Result<AppendedPrompt> {
        self.admit_input_routed(input, None, Some(route.subject()))
            .await
    }

    /// Admit interactive input that must join the named invocation's running
    /// turn (coordinated steering, A2A issue #2774). The caller's
    /// [`Self::with_admission_id`] becomes the durable row id, so same-id retries
    /// replay the committed row instead of appending twice.
    ///
    /// Unlike [`Self::admit_input`] with [`Self::with_steering_admission`],
    /// this never falls through to a fresh reservation when the target
    /// invocation ended: the typed [`SteeringTargetEnded`] error leaves no
    /// row or activation, so the caller can re-decide admission (for example
    /// fall back to a new task). The prompt binding can remain from the
    /// bind-then-append race, naming the now-ended invocation; it resolves
    /// to nothing once that invocation is terminal, so fresh admissions for
    /// the same message id proceed. Requires explicit frontend admission
    /// authority.
    pub async fn admit_input_steered(
        &self,
        input: &crate::config::Input,
        target_invocation: &str,
    ) -> Result<AppendedPrompt> {
        anyhow::ensure!(
            self.admission_authority.is_some(),
            "steering requires explicit frontend admission authority"
        );
        self.steer_admitted_content(input.message_content(), target_invocation)
            .await
    }

    /// Wait until the session's admission head names a provably terminal
    /// invocation (or no invocation at all), so a fixed admission's predecessor
    /// capture and its fenced append land against a stable tail. Steering
    /// (A2A, issue #2774) answers steered rows in continuation rounds under
    /// the previous invocation after that task's A2A follow already observed a
    /// boundary, so a context can be idle at the authority while the runtime
    /// head is still draining; a fresh admission must wait that drain out
    /// instead of capturing a predecessor the drain then overwrites.
    pub async fn wait_admission_head_drain(&self, timeout: std::time::Duration) -> Result<()> {
        // Cheap head-key read first: a session with no invocation at all must
        // not pay a transcript fetch, and only a named head needs the log to
        // prove its invocation terminal. The poll escalates so a long drain
        // does not hammer the log at the initial interval forever.
        let deadline = tokio::time::Instant::now() + timeout;
        let mut probe = ADMISSION_HEAD_PROBE;
        loop {
            if self
                .metadata_store
                .admission_head(&self.storage_key)
                .await?
                .is_none()
            {
                return Ok(());
            }
            let entries = self.load_durable_entries().await?;
            if self
                .metadata_store
                .active_admission(&self.storage_key, &entries)
                .await?
                .is_none()
            {
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                anyhow::bail!(
                    "session busy: admission head still draining steered work after {timeout:?}"
                );
            }
            tokio::time::sleep(probe).await;
            probe = (probe * 2).min(ADMISSION_HEAD_PROBE_CAP);
        }
    }

    async fn admit_input_routed(
        &self,
        input: &crate::config::Input,
        source_dir: Option<&std::path::Path>,
        confirmation_subject: Option<&str>,
    ) -> Result<AppendedPrompt> {
        let mut content = input.message_content();
        crate::nats_attachments::externalize_message_attachments(
            crate::nats_attachments::AttachmentLocation::new(
                &self.jetstream,
                self.attachment_replicas,
                &self.session_ref()?,
            ),
            &mut content,
            source_dir,
        )
        .await?;
        // Subscribe before admission: an already-running owner can consume the
        // message as soon as it is appended, before the frontend begins follow.
        let events = SessionEventStream::attach(
            self.jetstream.clone(),
            self.client.clone(),
            &self.storage_key,
        )
        .await?;
        let (lease_baseline, appended) =
            tokio::join!(self.lease_baseline(), self.append_user_content(content));
        let mut appended = appended?;
        appended.lease_baseline = crate::nats_lease::AdmissionBaseline::new(lease_baseline);
        appended.events = Some(Arc::new(tokio::sync::Mutex::new(Some(events))));
        if let Err(error) = self
            .publish_activation(appended.user_msg_seq, confirmation_subject, None)
            .await
        {
            log::warn!("admitted prompt requires activation retry: {error:#}");
        }
        Ok(appended)
    }

    /// Run a turn from a composed input while routing `PreToolUse` approval
    /// requests from the worker to an interactive frontend.
    pub async fn run_turn_input_with_tool_confirmation(
        &self,
        input: &crate::config::Input,
        source_dir: Option<&std::path::Path>,
        event_sink: Arc<dyn AgentEventSink>,
        pending_cancel: Option<tokio::sync::mpsc::Receiver<()>>,
        handler: Arc<crate::nats_tool_confirmation::ToolConfirmationHandler>,
    ) -> Result<NatsTurnResult> {
        let route = self.tool_confirmation_route(handler).await?;
        self.run_turn_input_with_tool_confirmation_route(
            input,
            source_dir,
            event_sink,
            pending_cancel,
            &route,
        )
        .await
    }

    /// Run a composed-input turn through an existing frontend confirmation route.
    pub async fn run_turn_input_with_tool_confirmation_route(
        &self,
        input: &crate::config::Input,
        source_dir: Option<&std::path::Path>,
        event_sink: Arc<dyn AgentEventSink>,
        pending_cancel: Option<tokio::sync::mpsc::Receiver<()>>,
        route: &crate::nats_tool_confirmation::ToolConfirmationRoute,
    ) -> Result<NatsTurnResult> {
        let mut content = input.message_content();
        crate::nats_attachments::externalize_message_attachments(
            crate::nats_attachments::AttachmentLocation::new(
                &self.jetstream,
                self.attachment_replicas,
                &self.session_ref()?,
            ),
            &mut content,
            source_dir,
        )
        .await?;
        self.run_turn_content(
            content,
            event_sink,
            pending_cancel,
            Some(route.subject()),
            RunTurnOptions::default(),
        )
        .await
    }

    async fn run_turn_content(
        &self,
        content: MessageContent,
        event_sink: Arc<dyn AgentEventSink>,
        pending_cancel: Option<tokio::sync::mpsc::Receiver<()>>,
        tool_confirmation_subject: Option<&str>,
        options: RunTurnOptions,
    ) -> Result<NatsTurnResult> {
        // Step 1: Append user message to durable log BEFORE activating.
        // The worker derives input from the last user message.
        let mut admitting = self.clone();
        admitting.admission_token_budget = options.token_budget;
        let appended = admitting.append_user_content(content).await?;
        self.follow_admitted_prompt(
            appended,
            event_sink,
            pending_cancel,
            tool_confirmation_subject,
            options,
        )
        .await
    }

    /// Follow a prompt already admitted and appended by a frontend. Its execution
    /// identity is retained even if a later turn replaces the session pointer.
    pub async fn follow_admitted_prompt(
        &self,
        appended: AppendedPrompt,
        event_sink: Arc<dyn AgentEventSink>,
        pending_cancel: Option<tokio::sync::mpsc::Receiver<()>>,
        tool_confirmation_subject: Option<&str>,
        options: RunTurnOptions,
    ) -> Result<NatsTurnResult> {
        Ok(self
            .follow_prompt(follow::FollowPromptOptions {
                appended,
                event_sink,
                pending_cancel,
                tool_confirmation_subject,
                options,
                boundary_options: None,
            })
            .await?
            .result)
    }

    /// Retract (delete) a queued user message by appending an EditEntries delete.
    ///
    /// This is used to retract a user message that was appended but not yet
    /// consumed by a worker. The retract is only valid before an assistant
    /// barrier (response) appears in the log. The edit-vs-deliver race is
    /// accepted as benign per design.
    ///
    /// # Arguments
    /// * `seq` - The JetStream sequence number of the user message to retract.
    ///
    /// # Returns
    /// The sequence number of the appended EditEntries entry.
    pub async fn retract_user_message(&self, seq: u64) -> Result<u64> {
        let log = NatsSessionLog::new_with_replicas(
            self.jetstream.clone(),
            self.storage_key.clone(),
            self.attachment_replicas,
        );
        let seq = usize::try_from(seq).context("JetStream seq does not fit into usize")?;
        let edit_entry = SessionLogEntry::EditEntries {
            from: seq,
            to: seq,
            replacements: vec![], // Empty = deletion
        };
        log.append_event_async(&edit_entry)
            .await
            .context("failed to append EditEntries for retraction")
    }

    /// Edit (replace) a queued user message by appending an EditEntries replace.
    ///
    /// This is used to edit a user message that was appended but not yet
    /// consumed by a worker. The edit is only valid before an assistant
    /// barrier (response) appears in the log. The edit-vs-deliver race is
    /// accepted as benign per design.
    ///
    /// # Arguments
    /// * `seq` - The JetStream sequence number of the user message to edit.
    /// * `new_text` - The replacement user-message text.
    ///
    /// # Returns
    /// The sequence number of the appended EditEntries entry.
    pub async fn edit_user_message(&self, seq: u64, new_text: String) -> Result<u64> {
        let log = NatsSessionLog::new_with_replicas(
            self.jetstream.clone(),
            self.storage_key.clone(),
            self.attachment_replicas,
        );
        let replacement_entry = SessionLogEntry::Message {
            id: Some(new_client_message_id()),
            role: MessageRole::User,
            content: MessageContent::Text(new_text),
            timestamp: None,
            fence_token: None,
        };
        let replacement_yaml = serde_yaml::to_string(&replacement_entry)
            .context("failed to serialize replacement entry for user-message edit")?;
        let seq = usize::try_from(seq).context("JetStream seq does not fit into usize")?;
        let edit_entry = SessionLogEntry::EditEntries {
            from: seq,
            to: seq,
            replacements: vec![replacement_yaml],
        };
        log.append_event_async(&edit_entry)
            .await
            .context("failed to append EditEntries for edit")
    }

    /// Load all durable entries from the session log.
    async fn load_durable_entries(&self) -> Result<Vec<(u64, SessionLogEntry)>> {
        let log = NatsSessionLog::new_with_replicas(
            self.jetstream.clone(),
            self.storage_key.clone(),
            self.attachment_replicas,
        );
        log.load_events_latest_async()
            .await
            .context("failed to load durable session log")
    }

    fn is_turn_completion_visible(
        entries: &[(u64, SessionLogEntry)],
        effective: Option<&[(u64, SessionLogEntry)]>,
        user_msg_seq: u64,
    ) -> bool {
        Self::is_follow_completion_visible(entries, effective, user_msg_seq, false)
    }

    fn is_follow_completion_visible(
        entries: &[(u64, SessionLogEntry)],
        effective: Option<&[(u64, SessionLogEntry)]>,
        user_msg_seq: u64,
        wait_for_interactions: bool,
    ) -> bool {
        let status = effective.map_or_else(
            || requested_seq_status(entries, user_msg_seq).ok(),
            |effective| {
                Some(requested_seq_status_with_effective(
                    entries,
                    effective,
                    user_msg_seq,
                ))
            },
        );
        let awaiting_hitl =
            crate::nats_worker::derive_pending_hitl_approvals(entries).is_ok_and(|pending| {
                pending.iter().any(|approval| {
                    approval.tool_round_seq > user_msg_seq
                        && (!wait_for_interactions
                            || !crate::interaction_checkpoint::guard::interaction_record_for_round(
                                effective.unwrap_or(entries),
                                approval.tool_round_seq,
                            ))
                })
            });
        status == Some(RequestedSeqStatus::Covered) || awaiting_hitl
    }

    /// Final assistant text and worker-reported failure for the current turn.
    pub(crate) fn extract_turn_outcome(
        entries: &[(u64, SessionLogEntry)],
        user_msg_seq: u64,
    ) -> (Option<String>, Option<String>) {
        let end = invocation_terminal_seq(entries, user_msg_seq).unwrap_or(u64::MAX);
        Self::extract_turn_outcome_bounded(entries, user_msg_seq, end)
    }

    /// Turn extraction with an explicit terminal bound, used when steered
    /// rows extended the invocation past its first terminator: the boundary
    /// result is then the invocation's last answer, through the latest
    /// TurnEnd covering the prompt.
    pub(crate) fn extract_turn_outcome_bounded(
        entries: &[(u64, SessionLogEntry)],
        user_msg_seq: u64,
        end: u64,
    ) -> (Option<String>, Option<String>) {
        (
            Self::extract_final_response(entries, user_msg_seq, end),
            Self::extract_turn_error(entries, user_msg_seq, end),
        )
    }

    /// Worker-reported failure for the current turn, if the turn ended in one.
    fn extract_turn_error(
        entries: &[(u64, SessionLogEntry)],
        user_msg_seq: u64,
        end: u64,
    ) -> Option<String> {
        entries
            .iter()
            .rev()
            .filter(|(seq, _)| *seq > user_msg_seq && *seq <= end)
            .find_map(|(_, entry)| match entry {
                SessionLogEntry::Error { message, .. } => Some(message.clone()),
                SessionLogEntry::Cancel {
                    requested_by: Some(reason),
                    ..
                } if crate::parse_timeout_terminal(reason).is_some() => Some(reason.clone()),
                _ => None,
            })
    }

    /// Extract final assistant response text for current turn from durable entries.
    fn extract_final_response(
        entries: &[(u64, SessionLogEntry)],
        user_msg_seq: u64,
        end: u64,
    ) -> Option<String> {
        let turn_entries: Vec<_> = entries
            .iter()
            .filter(|(seq, _)| *seq > user_msg_seq && *seq <= end)
            .cloned()
            .collect();

        // Apply mutations so retracted messages are excluded.
        let effective_entries =
            match harnx_core::session_reconstruct::apply_log_mutations_nats(&turn_entries) {
                Ok(entries) => entries,
                Err(err) => {
                    log::warn!(
                        "failed to apply NATS log mutations while extracting final response: {err}"
                    );
                    return None;
                }
            };
        // Find the last assistant message in effective entries for this turn only.
        for (_, entry) in effective_entries.iter().rev() {
            if let SessionLogEntry::Message { role, content, .. } = entry {
                if role.is_assistant() {
                    return Some(content.to_text());
                }
            }
        }
        None
    }
}

/// Result of a NATS session turn.
#[derive(Debug, Clone)]
pub struct NatsTurnResult {
    /// Final assistant response text (if any).
    pub response: Option<String>,
    /// Session ID (for resume/attach).
    pub session_id: String,
    /// Whether the turn was cancelled.
    pub was_cancelled: bool,
    /// Worker-side failure that ended the turn without an assistant reply.
    pub error: Option<String>,
    /// Sequence number of the appended user message (for retract/edit).
    pub user_msg_seq: u64,
    /// Client-generated message ID of the appended user message.
    pub user_msg_id: String,
}

/// Replay the default transcript view from the complete raw session log.
///
/// Emits a display-safe compaction block as `NoticeEvent::Info`, then kept and
/// later entries using the existing message/tool renderer. Sinks must display
/// Info notices for the marker to be visible.
///
/// `after_seq` is zero for a snapshot, then the last observed physical sequence
/// for append-only follow. Always pass the full raw log, not effective entries
/// or a follow delta: the shared view resolves mutations and marker ancestry.
/// A new compaction starts a new view block; previously printed text stays put.
pub fn replay_default_view_to_sink(
    entries: &[(u64, SessionLogEntry)],
    after_seq: u64,
    decl_map: &HashMap<String, ToolDeclaration>,
    sink: Arc<dyn AgentEventSink>,
) -> Result<()> {
    let mut view = harnx_core::transcript_view::default_view(entries)?;
    view.compaction = view
        .compaction
        .filter(|marker| marker.compaction_seq > after_seq);
    view.entries.retain(|(seq, _)| *seq > after_seq);
    replay_transcript_view_to_sink(&view, None, decl_map, sink);
    Ok(())
}

/// Replay a selected default or historical view, with an optional frontend hint.
/// The caller selects the view and any follow cursor before rendering. Sinks
/// must render Info notices to display the marker and sanitize them as needed.
pub fn replay_transcript_view_to_sink(
    view: &harnx_core::transcript_view::TranscriptView,
    marker_hint: Option<&str>,
    decl_map: &HashMap<String, ToolDeclaration>,
    sink: Arc<dyn AgentEventSink>,
) {
    use harnx_core::event::NoticeEvent;

    if let Some(marker) = &view.compaction {
        let hint = marker_hint.unwrap_or("earlier history archived");
        sink.emit(AgentEvent::Notice(NoticeEvent::Info(format!(
            "── Compaction {}: {hint} ──\n{}\n",
            marker.compaction_seq, marker.summary
        ))));
    }
    replay_entries_to_sink_with_decls(&view.entries, decl_map, sink);
}

/// Replay stored transcript entries synchronously through a frontend's text sink.
///
/// Entries are rendered in the supplied order, including every user message.
/// To render an effective snapshot, callers must apply log mutations first; this
/// helper does not resolve edits or rewinds. Control entries remain silent except
/// for the existing cancellation and error notices.
///
/// Physical sequences are preserved for `LogSeqAssigned` events. Logical indices
/// are relative to the active context window in this slice (after its last
/// compaction), so passing a follow delta starts a new numbering window. Entries
/// before that window still render, but without sequence assignments.
pub fn replay_entries_to_sink(entries: &[(u64, SessionLogEntry)], sink: Arc<dyn AgentEventSink>) {
    replay_entries_to_sink_with_decls(entries, &HashMap::new(), sink);
}

/// Replay stored transcript entries with tool display templates from `decl_map`.
pub fn replay_entries_to_sink_with_decls(
    entries: &[(u64, SessionLogEntry)],
    decl_map: &HashMap<String, ToolDeclaration>,
    sink: Arc<dyn AgentEventSink>,
) {
    let history_window = active_context_window(entries);
    let replay = ReplayRender::new(decl_map, entries);
    for (index, (seq, entry)) in entries.iter().enumerate() {
        render_log_entry_to_sink(
            entry,
            *seq,
            &history_window,
            &replay.entry(index),
            sink.clone(),
        );
    }
}

/// Display inputs shared by every entry of one replay.
struct ReplayRender<'a> {
    decl_map: &'a HashMap<String, ToolDeclaration>,
    /// Coalescing keys persisted on the replayed tool results, by the index
    /// of the `ToolCalls` entry they answer and then by call ID. Providers
    /// may reuse call IDs across rounds, so a result pairs with the latest
    /// earlier round holding its ID. Replay never recomputes a key from the
    /// current declarations: a call whose result has no persisted key
    /// (legacy, interrupted, refused, or not yet in this slice) replays
    /// unkeyed.
    round_keys: HashMap<usize, HashMap<String, String>>,
}

/// The replay inputs for one entry: shared display state plus the keys
/// persisted for that entry's round, when it is a `ToolCalls` entry.
struct ReplayEntry<'a> {
    decl_map: &'a HashMap<String, ToolDeclaration>,
    coalesce_keys: Option<&'a HashMap<String, String>>,
}

impl<'a> ReplayRender<'a> {
    fn new(
        decl_map: &'a HashMap<String, ToolDeclaration>,
        entries: &[(u64, SessionLogEntry)],
    ) -> Self {
        let mut open_rounds: HashMap<&str, usize> = HashMap::new();
        let mut round_keys: HashMap<usize, HashMap<String, String>> = HashMap::new();
        for (index, (_, entry)) in entries.iter().enumerate() {
            match entry {
                SessionLogEntry::ToolCalls { calls, .. } => {
                    for id in calls.iter().filter_map(|call| call.id.as_deref()) {
                        open_rounds.insert(id, index);
                    }
                }
                SessionLogEntry::ToolResults { results, .. } => {
                    for output in results {
                        let (Some(id), Some(key)) = (&output.id, &output.coalesce_key) else {
                            continue;
                        };
                        if let Some(&round) = open_rounds.get(id.as_str()) {
                            round_keys
                                .entry(round)
                                .or_default()
                                .insert(id.clone(), key.clone());
                        }
                    }
                }
                _ => {}
            }
        }
        Self {
            decl_map,
            round_keys,
        }
    }

    fn entry(&self, index: usize) -> ReplayEntry<'_> {
        ReplayEntry {
            decl_map: self.decl_map,
            coalesce_keys: self.round_keys.get(&index),
        }
    }
}

fn render_log_entry_to_sink(
    entry: &SessionLogEntry,
    physical_seq: u64,
    history_window: &ActiveContextWindow<'_, (u64, SessionLogEntry)>,
    replay: &ReplayEntry<'_>,
    sink: Arc<dyn AgentEventSink>,
) {
    let rendered = match entry {
        SessionLogEntry::Message { role, content, .. } => {
            render_message_entry(role, content, &sink);
            true
        }
        SessionLogEntry::ToolCalls { text, calls, .. } => {
            render_tool_calls_entry(text, calls, replay, &sink);
            true
        }
        SessionLogEntry::ToolResults { results, .. } => {
            render_tool_results_entry(results, replay.decl_map, &sink);
            false
        }
        SessionLogEntry::Cancel { .. } => {
            render_cancel_entry(&sink);
            false
        }
        SessionLogEntry::Error { message, .. } => {
            render_error_entry(message, &sink);
            false
        }
        // Control state is hydrated separately from human transcript output.
        // Rendering these here would duplicate live advisory events on reattach.
        SessionLogEntry::SubAgentStarted { .. }
        | SessionLogEntry::HandoffCommitted { .. }
        | SessionLogEntry::HitlApprovalRequested { .. }
        | SessionLogEntry::HitlApprovalDecision { .. }
        | SessionLogEntry::ToolCallCompleted { .. }
        | SessionLogEntry::InteractionRequested { .. }
        | SessionLogEntry::SuspensionReady { .. }
        | SessionLogEntry::InteractionResponse { .. }
        | SessionLogEntry::SurfaceAction { .. } => false,
        SessionLogEntry::DataUrls { .. }
        | SessionLogEntry::Compress { .. }
        | SessionLogEntry::TurnEnd { .. }
        | SessionLogEntry::Clear
        | SessionLogEntry::EditEntries { .. }
        | SessionLogEntry::Rewind { .. }
        | SessionLogEntry::CompactRequest { .. }
        | SessionLogEntry::CompactResult { .. }
        | SessionLogEntry::AdmissionClosed { .. }
        | SessionLogEntry::Unknown => false,
    };
    if rendered {
        for logical_index in logical_indices_for_entry(physical_seq, entry, history_window) {
            sink.emit(AgentEvent::Session(SessionEvent::LogSeqAssigned {
                seq: logical_index,
            }));
        }
    }
    // Note: ToolResults fence_token is not currently exposed in the entry type
    // (it belongs to ToolCalls which should be followed by ToolResults)
}

fn emit_live_logical_seq_for_physical(
    physical_seq: u64,
    history_window: &ActiveContextWindow<'_, (u64, SessionLogEntry)>,
    sink: &Arc<dyn AgentEventSink>,
    emitted_logical_seqs: &mut HashSet<usize>,
) -> Option<usize> {
    let logical_index = history_window
        .logical_indices_for_physical(physical_seq)
        .last()?;
    emit_deduped_logical_seq(logical_index, sink, emitted_logical_seqs);
    Some(logical_index)
}

/// Whether another flush can still happen for this turn.
#[derive(Clone, Copy, PartialEq, Eq)]
enum AdvisoryFlush {
    /// Mid-turn. With no reconstructed log to decorate against, advisories stay
    /// queued so a later flush can stamp them.
    Live,
    /// Last flush of the turn. Nothing runs after this, so holding an advisory
    /// means losing it — emit it undecorated instead.
    Final,
}

fn flush_pending_advisories(
    pending_advisories: &mut VecDeque<crate::nats_event_sink::AdvisoryEnvelope>,
    effective_entries: Option<&[(u64, SessionLogEntry)]>,
    sink: &Arc<dyn AgentEventSink>,
    emitted_logical_seqs: &mut HashSet<usize>,
    mode: AdvisoryFlush,
    live: &crate::nats_event_sink::LiveEventState,
    last_durable_seq: u64,
) {
    // A `Cancel` accepted after an advisory was queued can retroactively drop
    // it, so the fence is re-checked here rather than trusted from queueing.
    pending_advisories.retain(|envelope| live.should_render(envelope, last_durable_seq));
    let window = match effective_entries {
        Some(entries) => Some(active_context_window(entries)),
        // Reconstruction failed, or no durable load has succeeded yet.
        None if mode == AdvisoryFlush::Live => return,
        None => None,
    };
    while let Some(envelope) = pending_advisories.pop_front() {
        if !live.should_render(&envelope, last_durable_seq) {
            continue;
        }
        // `after_seq` may point at a physical mutation entry that reconstruction
        // intentionally removes. Sequence decoration is therefore best-effort;
        // never hold a live streaming advisory forever merely because that
        // physical seq has no effective logical entry.
        if let Some(window) = &window {
            let _ = emit_live_logical_seq_for_physical(
                envelope.after_seq,
                window,
                sink,
                emitted_logical_seqs,
            );
        }
        if !matches!(
            envelope.event,
            AgentEvent::Session(SessionEvent::LogSeqAssigned { .. })
        ) {
            sink.emit(envelope.event);
        }
    }
}

/// Assign logical `LogSeqAssigned` seqs for every renderable row in the active
/// window, deduped. Metadata lives outside the transcript, so an uncompacted
/// transcript is authoritative from its first physical user entry.
///
/// Live worker rows (streamed assistant/tool events) are numbered via advisory
/// translation; the shared dedup set keeps this pass and that path consistent.
fn emit_all_logical_seqs_for_window(
    effective_entries: Option<&[(u64, SessionLogEntry)]>,
    sink: &Arc<dyn AgentEventSink>,
    emitted_logical_seqs: &mut HashSet<usize>,
) {
    let Some(effective_entries) = effective_entries else {
        return;
    };
    let window = active_context_window(effective_entries);
    // The logical index of a row is its position within the active window.
    // Iterate the window slice directly so the
    // logical index stays aligned even when a boundary trims a pre-window prefix.
    for (logical_index, (_js_seq, entry)) in window.entries().iter().enumerate() {
        let renders = matches!(
            entry,
            SessionLogEntry::Message { .. } | SessionLogEntry::ToolCalls { .. }
        );
        if renders {
            emit_deduped_logical_seq(logical_index, sink, emitted_logical_seqs);
        }
    }
}

fn emit_deduped_logical_seq(
    logical_index: usize,
    sink: &Arc<dyn AgentEventSink>,
    emitted_logical_seqs: &mut HashSet<usize>,
) {
    if emitted_logical_seqs.insert(logical_index) {
        sink.emit(AgentEvent::Session(SessionEvent::LogSeqAssigned {
            seq: logical_index,
        }));
    }
}

pub(crate) fn logical_indices_for_entry(
    physical_seq: u64,
    entry: &SessionLogEntry,
    history_window: &ActiveContextWindow<'_, (u64, SessionLogEntry)>,
) -> Vec<usize> {
    let logical_indices: Vec<usize> = history_window
        .logical_indices_for_physical(physical_seq)
        .collect();
    if logical_indices.len() <= 1 {
        return logical_indices;
    }
    match entry {
        SessionLogEntry::Message { role, .. } if role.is_user() => history_window
            .entries()
            .iter()
            .enumerate()
            .filter_map(|(logical_index, (candidate_seq, candidate))| {
                (*candidate_seq == physical_seq
                    && matches!(candidate, SessionLogEntry::Message { role, .. } if role.is_user()))
                .then_some(logical_index)
            })
            .collect(),
        _ => logical_indices.into_iter().rev().take(1).collect(),
    }
}

fn render_message_entry(
    role: &harnx_core::message::MessageRole,
    content: &harnx_core::message::MessageContent,
    sink: &Arc<dyn AgentEventSink>,
) {
    if role.is_assistant() {
        use harnx_core::event::ModelEvent;
        sink.emit(AgentEvent::Model(ModelEvent::Final {
            output: content.to_transcript_text(),
            usage: Default::default(),
        }));
    } else if role.is_user() {
        sink.emit(AgentEvent::User(UserEvent::Message {
            content: content.to_transcript_text(),
        }));
    }
}

fn render_tool_calls_entry(
    text: &str,
    calls: &[ToolCall],
    replay: &ReplayEntry<'_>,
    sink: &Arc<dyn AgentEventSink>,
) {
    use harnx_core::event::{ContentBlock, ToolEvent, ToolKind};

    // Emit calls before the round's text even though live turns stream text
    // first: moving `text` above `calls` changes `harnx dump session`, ACP
    // `session/load`, and TUI `session_overlay` ordering. Folding renderers
    // (`lifecycle.rs`, `history_projection.rs`) read the log directly; ACP
    // clients handle load order per `crates/harnx-serve/docs/clients.md`.
    let decl_map = replay.decl_map;
    for call in calls {
        let raw_fallback = match &call.arguments {
            serde_json::Value::Null => String::new(),
            _ => crate::utils::pretty_yaml_block(&call.arguments),
        };
        let markdown =
            crate::tool::render_call_for_display(call, &call.arguments, &raw_fallback, decl_map);
        let kind = decl_map
            .get(&call.name)
            .and_then(|decl| decl.kind)
            .unwrap_or(ToolKind::Other);
        sink.emit(AgentEvent::Tool(ToolEvent::Started {
            id: call.id.clone().unwrap_or_default(),
            name: call.name.clone(),
            kind,
            markdown,
            input: call.arguments.clone(),
            locations: vec![],
            coalesce_key: call
                .id
                .as_ref()
                .and_then(|id| replay.coalesce_keys?.get(id).cloned()),
        }));
    }

    if !text.is_empty() {
        sink.emit(AgentEvent::Model(ModelEvent::MessageChunk {
            blocks: vec![ContentBlock::Text(text.to_string())],
        }));
    }
}

fn render_tool_results_entry(
    results: &[harnx_core::session::ToolOutput],
    decl_map: &HashMap<String, ToolDeclaration>,
    sink: &Arc<dyn AgentEventSink>,
) {
    use harnx_core::event::ToolEvent;

    for result in results {
        let markdown = result.markdown.clone().or_else(|| {
            let call = ToolCall::new(
                result.name.clone(),
                serde_json::Value::Null,
                result.id.clone(),
                None,
            );
            let raw_fallback = harnx_core::tool::extract_user_display_text(&result.output)
                .unwrap_or_else(|| crate::utils::pretty_yaml_block(&result.output));
            crate::tool::render_result_for_display(&call, &result.output, &raw_fallback, decl_map)
        });
        sink.emit(AgentEvent::Tool(ToolEvent::Completed {
            id: result.id.clone().unwrap_or_default(),
            output: result.output.clone(),
            markdown,
        }));
    }
}

fn render_cancel_entry(sink: &Arc<dyn AgentEventSink>) {
    use harnx_core::event::NoticeEvent;

    sink.emit(AgentEvent::Notice(NoticeEvent::Warning(
        "Session cancelled".to_string(),
    )));
}

fn render_error_entry(message: &str, sink: &Arc<dyn AgentEventSink>) {
    use harnx_core::event::NoticeEvent;

    sink.emit(AgentEvent::Notice(NoticeEvent::Error(message.to_string())));
}

/// Send a control command to a remote session.
///
/// Helper for frontends to send cancel/set-pending without full NatsSession.
pub async fn send_control_command(
    client: &async_nats::Client,
    session_id: &str,
    command: ControlCommand,
) -> Result<()> {
    publish_control_command(client, session_id, &command).await
}

/// Test-only session/log construction shared by `nats_session`'s broker-backed
/// tests, so each one doesn't hand-roll the client/jetstream/config wiring.
#[cfg(test)]
pub(crate) mod test_support {
    use super::*;

    /// Explicit 24-hour parent fixture for tests of sub-agent presentation,
    /// attachments and cancellation. Deadline/admission tests use real parents.
    pub(crate) fn inherited_tool_context() -> harnx_toolset::AutonomousRunContext {
        let now = chrono::Utc::now();
        let parent = crate::nats_session_metadata::RunLimitsRecord::admit_root(
            Default::default(),
            Default::default(),
            now,
            Default::default(),
            None,
            crate::nats_session_metadata::CallTimeoutOverride::Omitted,
        )
        .unwrap();
        harnx_toolset::AutonomousRunContext {
            snapshot: serde_json::to_value(parent).unwrap(),
            started_at_ms: now.timestamp_millis().try_into().unwrap(),
        }
    }

    #[async_trait::async_trait]
    pub(crate) trait InheritedTestTool: harnx_toolset::Toolset {
        async fn invoke_inherited(
            &self,
            tool: &str,
            args: serde_json::Value,
            cancel: tokio_util::sync::CancellationToken,
        ) -> Result<serde_json::Value, harnx_toolset::ToolInvokeError> {
            let parent = args["__harnx_parent_session_id"]
                .as_str()
                .map(str::to_owned);
            self.invoke_with_context(harnx_toolset::ToolInvocation {
                tool: tool.into(),
                args,
                cancel,
                context: harnx_toolset::ToolInvocationContext {
                    call_id: uuid::Uuid::new_v4().to_string(),
                    invoking_session_id: parent,
                    run_context: Some(inherited_tool_context()),
                    ..Default::default()
                },
            })
            .await
        }
    }
    impl<T: harnx_toolset::Toolset + ?Sized> InheritedTestTool for T {}

    pub(crate) async fn append_admitted_user(
        log: &NatsSessionLog,
        id: &str,
        text: &str,
    ) -> Result<u64> {
        use crate::nats_session_metadata::{AdmissionAuthority, InvocationAdmission};
        let store = SessionMetadataStore::ensure(log.jetstream(), 1).await?;
        let entries = log.load_events_latest_async().await?;
        let intent = match store.active_admission(log.storage_key(), &entries).await? {
            Some(active) => active,
            None => {
                store
                    .reserve_admission(
                        log.storage_key(),
                        &InvocationAdmission::new(
                            &AdmissionAuthority::External {
                                admitted_at: chrono::Utc::now(),
                            },
                            id.to_owned(),
                            None,
                            None,
                        ),
                        &entries,
                    )
                    .await?
            }
        };
        store
            .bind_prompt_admission(log.storage_key(), id, intent.invocation_id.as_str())
            .await?;
        log.append_event_async(&SessionLogEntry::Message {
            id: Some(id.to_owned()),
            role: MessageRole::User,
            content: MessageContent::Text(text.to_owned()),
            timestamp: None,
            fence_token: None,
        })
        .await
    }

    pub(crate) async fn session_with_log(
        server: &crate::nats_test_common::NatsServerHandle,
        agent: &str,
        id: &str,
    ) -> (NatsSession, NatsSessionLog) {
        let initializer = SessionInitializer::named(agent, Default::default());
        Box::pin(session_with_log_from(server, initializer, id)).await
    }

    /// [`session_with_log`] with a stream of its own, for tests of what only
    /// that layout allows: deleting the stream or single messages from it.
    pub(crate) async fn legacy_session_with_log(
        server: &crate::nats_test_common::NatsServerHandle,
        agent: &str,
        id: &str,
    ) -> (NatsSession, NatsSessionLog) {
        let initializer = SessionInitializer::named(agent, Default::default())
            .with_log_layout(crate::session_log_layout::SessionLogLayout::Legacy)
            .unwrap();
        Box::pin(session_with_log_from(server, initializer, id)).await
    }

    async fn session_with_log_from(
        server: &crate::nats_test_common::NatsServerHandle,
        initializer: SessionInitializer,
        id: &str,
    ) -> (NatsSession, NatsSessionLog) {
        let client = async_nats::connect(server.url()).await.unwrap();
        let js = jetstream::new(client.clone());
        let config = NatsSessionConfig {
            cluster: "local".into(),
            initializer,
            session_id: Some(id.into()),
            activation_route: SessionActivationRoute::ClusterShared,
        };
        let session = NatsSession::new(
            config,
            client,
            js.clone(),
            harnx_core::abort::create_abort_signal(),
        )
        .await
        .unwrap()
        .with_external_admission();
        let log = NatsSessionLog::new_with_replicas(
            js,
            session.storage_key.clone(),
            session.attachment_replicas,
        );
        (session, log)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    struct TestSink {
        count: Arc<AtomicUsize>,
        events: Mutex<Vec<AgentEvent>>,
    }
    impl AgentEventSink for TestSink {
        fn emit(&self, event: AgentEvent) {
            self.count.fetch_add(1, Ordering::SeqCst);
            self.events.lock().unwrap().push(event);
        }
    }

    #[test]
    fn appended_prompt_exposes_admission_correlation() {
        harnx_core::require_nextest();
        let appended = AppendedPrompt {
            user_msg_id: "admitted-message".to_owned(),
            user_msg_seq: u64::MAX,
            execution_id: Some("execution".to_owned()),
            events: None,
            live: None,
            lease_baseline: Default::default(),
        };
        assert_eq!(appended.user_msg_id(), "admitted-message");
        assert_eq!(appended.user_msg_seq(), u64::MAX);
        assert_eq!(appended.execution_id(), Some("execution"));
    }

    #[test]
    fn default_run_turn_options_keep_execution_budget_unbounded() {
        // TUI and WebUI use run_turn_input* methods, which delegate with this
        // default. The lease-acquisition budget is independent of these options.
        let options = RunTurnOptions::default();
        assert_eq!(options.token_budget, None);
        assert_eq!(options.orphan_timeout, None);
    }

    #[test]
    fn orphan_timeout_rounds_up_to_watchdog_check_intervals() {
        let watchdog =
            SessionLeaseWatchdog::with_orphan_timeout(Some(std::time::Duration::from_secs(5)));
        assert_eq!(watchdog.missing_checks_limit, 3);

        let minimum =
            SessionLeaseWatchdog::with_orphan_timeout(Some(std::time::Duration::from_millis(1)));
        assert_eq!(minimum.missing_checks_limit, 1);
    }

    #[test]
    fn activation_timeout_reports_configured_value() {
        use metrics_util::{
            debugging::{DebugValue, DebuggingRecorder},
            CompositeKey, MetricKind,
        };

        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();
        metrics::with_local_recorder(&recorder, || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .start_paused(true)
                .build()
                .expect("test runtime")
                .block_on(async {
                    let configured = std::time::Duration::from_secs(7);
                    let mut watchdog = SessionLeaseWatchdog::with_timeouts(None, configured);
                    assert_eq!(
                        watchdog.lease_acquisition_timeout(tokio::time::Instant::now()),
                        None
                    );
                    tokio::time::advance(configured).await;
                    let reason = watchdog
                        .lease_acquisition_timeout(tokio::time::Instant::now())
                        .expect("unclaimed activation must time out");
                    assert!(reason.contains("No worker claimed this session within 7 seconds"));
                    watchdog.saw_lease = true;
                    assert_eq!(
                        watchdog.lease_acquisition_timeout(tokio::time::Instant::now()),
                        None,
                        "the startup budget must not apply after a lease was observed"
                    );
                });
        });
        let expected = CompositeKey::new(
            MetricKind::Counter,
            metrics::Key::from_static_name(harnx_metrics::ACTIVATION_CLAIM_DEADLINES_TOTAL),
        );
        assert!(snapshotter
            .snapshot()
            .into_vec()
            .iter()
            .any(|(key, _, _, value)| { key == &expected && *value == DebugValue::Counter(1) }));
    }

    /// A turn's last flush must not swallow notices just because the durable log
    /// could not be reconstructed. Holding them there loses them, and losing the
    /// "exhausted retries" warning is the whole reason this queue gets flushed.
    #[test]
    fn final_flush_emits_advisories_when_the_log_cannot_be_reconstructed() {
        use harnx_core::event::NoticeEvent;

        let count = Arc::new(AtomicUsize::new(0));
        let sink: Arc<dyn AgentEventSink> = Arc::new(TestSink {
            count: Arc::clone(&count),
            events: Mutex::new(Vec::new()),
        });
        let mut pending = VecDeque::from(vec![crate::nats_event_sink::AdvisoryEnvelope::new(
            7,
            AgentEvent::Notice(NoticeEvent::Warning("exhausted retries".to_string())),
        )]);
        let live = crate::nats_event_sink::LiveEventState::default();
        let mut emitted = HashSet::new();

        // Live: nothing to decorate against, so wait for a later flush.
        flush_pending_advisories(
            &mut pending,
            None,
            &sink,
            &mut emitted,
            AdvisoryFlush::Live,
            &live,
            0,
        );
        assert_eq!(pending.len(), 1, "live flush must retain, not drop");
        assert_eq!(
            count.load(Ordering::SeqCst),
            0,
            "live flush must not emit yet"
        );

        // Final: no later flush exists, so emit undecorated rather than lose it.
        flush_pending_advisories(
            &mut pending,
            None,
            &sink,
            &mut emitted,
            AdvisoryFlush::Final,
            &live,
            0,
        );
        assert!(pending.is_empty(), "final flush must drain the queue");
        // The point of the test: drained AND delivered, not drained by dropping.
        assert_eq!(
            count.load(Ordering::SeqCst),
            1,
            "final flush must emit the notice, not discard it"
        );
    }

    fn test_entries(entries: &[(u64, MessageRole, &str)]) -> Vec<(u64, SessionLogEntry)> {
        entries
            .iter()
            .map(|(seq, role, text)| {
                (
                    *seq,
                    SessionLogEntry::Message {
                        id: None,
                        role: *role,
                        content: MessageContent::Text((*text).to_string()),
                        timestamp: None,
                        fence_token: None,
                    },
                )
            })
            .collect()
    }

    #[test]
    fn assistant_message_is_not_a_durable_turn_end() {
        let entries = test_entries(&[
            (1, MessageRole::User, "question"),
            (2, MessageRole::Assistant, "intermediate stop-hook response"),
        ]);

        assert!(
            !NatsSession::is_turn_completion_visible(&entries, None, 1),
            "an assistant row may still be followed by stop-hook or pending-context work"
        );
        let mut durably_ended = entries;
        durably_ended.push((
            3,
            SessionLogEntry::TurnEnd {
                context_tokens: None,
                through_seq: 1,
                fence_token: 7,
                timestamp: None,
                usage: None,
            },
        ));
        assert!(NatsSession::is_turn_completion_visible(
            &durably_ended,
            None,
            1
        ));
    }

    #[test]
    fn turn_end_does_not_complete_a_later_queued_user() {
        let entries = vec![
            (
                1,
                SessionLogEntry::Message {
                    id: None,
                    role: MessageRole::User,
                    content: MessageContent::Text("first".to_string()),
                    timestamp: None,
                    fence_token: None,
                },
            ),
            (
                2,
                SessionLogEntry::Message {
                    id: None,
                    role: MessageRole::User,
                    content: MessageContent::Text("queued".to_string()),
                    timestamp: None,
                    fence_token: None,
                },
            ),
            (
                3,
                SessionLogEntry::TurnEnd {
                    context_tokens: None,
                    through_seq: 1,
                    fence_token: 7,
                    timestamp: None,
                    usage: None,
                },
            ),
        ];
        assert!(!NatsSession::is_turn_completion_visible(&entries, None, 2));
    }

    #[test]
    fn pending_hitl_only_completes_user_messages_in_its_tool_round() {
        let entries = vec![
            (
                1,
                SessionLogEntry::Message {
                    id: None,
                    role: MessageRole::User,
                    content: MessageContent::Text("approval turn".to_string()),
                    timestamp: None,
                    fence_token: None,
                },
            ),
            (
                2,
                SessionLogEntry::ToolCalls {
                    text: "needs approval".to_string(),
                    thought: None,
                    calls: vec![harnx_core::tool::ToolCall::new(
                        "search".to_string(),
                        serde_json::json!({}),
                        Some("approval-call".to_string()),
                        None,
                    )],
                    timestamp: None,
                    fence_token: Some(7),
                },
            ),
            (
                3,
                SessionLogEntry::Message {
                    id: None,
                    role: MessageRole::User,
                    content: MessageContent::Text("queued later turn".to_string()),
                    timestamp: None,
                    fence_token: None,
                },
            ),
            (
                4,
                SessionLogEntry::HitlApprovalRequested {
                    tool_call_id: "approval-call".to_string(),
                    summary: "Approve search".to_string(),
                    fence_token: 7,
                },
            ),
        ];

        assert!(NatsSession::is_turn_completion_visible(&entries, None, 1));
        assert!(
            !NatsSession::is_turn_completion_visible(&entries, None, 3),
            "an approval requested after a queued user still belongs to the earlier tool round"
        );
    }

    #[test]
    fn durable_error_and_cancel_are_terminal_without_an_advisory() {
        let mut failed = test_entries(&[(1, MessageRole::User, "question")]);
        failed.push((
            2,
            SessionLogEntry::Error {
                message: "worker failed".to_string(),
                fence_token: 7,
                timestamp: None,
            },
        ));
        assert_eq!(
            requested_seq_status(&failed, 1).unwrap(),
            RequestedSeqStatus::Covered
        );

        let mut cancelled = test_entries(&[(1, MessageRole::User, "question")]);
        cancelled.push((
            2,
            SessionLogEntry::Cancel {
                fence_token: 7,
                cancellation_id: None,
                requested_by: None,
                timestamp: None,
            },
        ));
        assert_eq!(
            requested_seq_status(&cancelled, 1).unwrap(),
            RequestedSeqStatus::Covered
        );
    }

    #[test]
    fn retracted_request_is_covered_only_when_no_replacement_or_pending_work_remains() {
        let mut retracted = test_entries(&[(1, MessageRole::User, "withdrawn")]);
        retracted.push((
            2,
            SessionLogEntry::EditEntries {
                from: 1,
                to: 1,
                replacements: vec![],
            },
        ));
        assert_eq!(
            requested_seq_status(&retracted, 1).unwrap(),
            RequestedSeqStatus::Covered
        );

        let replacement = serde_yaml::to_string(&SessionLogEntry::Message {
            id: None,
            role: MessageRole::User,
            content: MessageContent::Text("replacement".to_string()),
            timestamp: None,
            fence_token: None,
        })
        .unwrap();
        let mut replaced = test_entries(&[(1, MessageRole::User, "original")]);
        replaced.push((
            2,
            SessionLogEntry::EditEntries {
                from: 1,
                to: 1,
                replacements: vec![replacement],
            },
        ));
        assert_eq!(
            requested_seq_status(&replaced, 1).unwrap(),
            RequestedSeqStatus::Pending
        );
    }

    #[test]
    fn test_render_message_entry() {
        let count = Arc::new(AtomicUsize::new(0));
        let sink = Arc::new(TestSink {
            count: Arc::clone(&count),
            events: Mutex::new(Vec::new()),
        });

        // Test assistant message
        let entry = SessionLogEntry::Message {
            id: None,
            role: MessageRole::Assistant,
            content: MessageContent::Text("Hello".to_string()),
            timestamp: None,
            fence_token: None,
        };
        let empty: Vec<(u64, SessionLogEntry)> = vec![];
        let window = active_context_window(&empty);
        render_log_entry_to_sink(
            &entry,
            0,
            &window,
            &ReplayRender::new(&HashMap::new(), &[]).entry(0),
            sink.clone(),
        );
        assert_eq!(count.load(Ordering::SeqCst), 1);

        // Test user message
        let entry = SessionLogEntry::Message {
            id: None,
            role: MessageRole::User,
            content: MessageContent::Text("Hi".to_string()),
            timestamp: None,
            fence_token: None,
        };
        let empty: Vec<(u64, SessionLogEntry)> = vec![];
        let window = active_context_window(&empty);
        render_log_entry_to_sink(
            &entry,
            0,
            &window,
            &ReplayRender::new(&HashMap::new(), &[]).entry(0),
            sink.clone(),
        );
        assert_eq!(count.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn test_replay_entries_includes_all_user_messages() {
        let count = Arc::new(AtomicUsize::new(0));
        let sink = Arc::new(TestSink {
            count: Arc::clone(&count),
            events: Mutex::new(Vec::new()),
        });

        let effective_history = test_entries(&[
            (1, MessageRole::User, "first user"),
            (2, MessageRole::Assistant, "assistant"),
            (3, MessageRole::User, "current user"),
        ]);

        replay_entries_to_sink(&effective_history, sink.clone());

        // Metadata is outside the transcript, so the first user row is logical
        // zero and sequence assignment is immediately authoritative.
        assert_eq!(count.load(Ordering::SeqCst), 6);
        let rendered_messages: Vec<String> = sink
            .events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|event| match event {
                AgentEvent::User(UserEvent::Message { content }) => Some(content.clone()),
                AgentEvent::Model(harnx_core::event::ModelEvent::Final { output, .. }) => {
                    Some(output.clone())
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            rendered_messages,
            vec!["first user", "assistant", "current user"]
        );
        let replayed_seqs: Vec<usize> = sink
            .events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|event| match event {
                AgentEvent::Session(SessionEvent::LogSeqAssigned { seq }) => Some(*seq),
                _ => None,
            })
            .collect();
        assert_eq!(replayed_seqs, vec![0, 1, 2]);
    }

    #[test]
    fn test_replay_without_compaction_emits_row_seqs() {
        let count = Arc::new(AtomicUsize::new(0));
        let sink = Arc::new(TestSink {
            count: Arc::clone(&count),
            events: Mutex::new(Vec::new()),
        });

        let effective_history = test_entries(&[
            (1, MessageRole::User, "first user"),
            (2, MessageRole::Assistant, "assistant"),
            (3, MessageRole::User, "current user"),
        ]);

        replay_entries_to_sink(&effective_history, sink.clone());

        let replayed_seqs: Vec<usize> = sink
            .events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|event| match event {
                AgentEvent::Session(SessionEvent::LogSeqAssigned { seq }) => Some(*seq),
                _ => None,
            })
            .collect();
        assert_eq!(replayed_seqs, vec![0, 1, 2]);
    }

    #[test]
    fn test_emit_all_logical_seqs_numbers_every_renderable_window_row() {
        let count = Arc::new(AtomicUsize::new(0));
        let sink = Arc::new(TestSink {
            count: Arc::clone(&count),
            events: Mutex::new(Vec::new()),
        });
        let sink_trait: Arc<dyn AgentEventSink> = sink.clone();
        let user_msg_id = "live-user".to_string();
        let effective_history = vec![
            (
                3,
                SessionLogEntry::Message {
                    id: Some("legacy-user".to_string()),
                    role: MessageRole::User,
                    content: MessageContent::Text("legacy".to_string()),
                    timestamp: None,
                    fence_token: None,
                },
            ),
            (
                3,
                SessionLogEntry::Message {
                    id: Some(user_msg_id.clone()),
                    role: MessageRole::User,
                    content: MessageContent::Text("live user".to_string()),
                    timestamp: None,
                    fence_token: None,
                },
            ),
            (
                4,
                SessionLogEntry::Message {
                    id: Some("assistant".to_string()),
                    role: MessageRole::Assistant,
                    content: MessageContent::Text("reply".to_string()),
                    timestamp: None,
                    fence_token: None,
                },
            ),
        ];
        let mut emitted_logical_seqs = HashSet::new();

        emit_all_logical_seqs_for_window(
            Some(&effective_history),
            &sink_trait,
            &mut emitted_logical_seqs,
        );

        // Every message row is numbered by its logical position, deduped and
        // in order.
        let assigned_seqs: Vec<usize> = sink
            .events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|event| match event {
                AgentEvent::Session(SessionEvent::LogSeqAssigned { seq }) => Some(*seq),
                _ => None,
            })
            .collect();
        assert_eq!(assigned_seqs, vec![0, 1, 2]);
    }

    #[test]
    fn test_logical_indices_for_entry_user_fans_out_shared_seq() {
        let effective_history = vec![
            (
                51,
                SessionLogEntry::Message {
                    id: Some("u1".to_string()),
                    role: MessageRole::User,
                    content: MessageContent::Text("u1".to_string()),
                    timestamp: None,
                    fence_token: None,
                },
            ),
            (
                51,
                SessionLogEntry::Message {
                    id: Some("u2".to_string()),
                    role: MessageRole::User,
                    content: MessageContent::Text("u2".to_string()),
                    timestamp: None,
                    fence_token: None,
                },
            ),
            (
                51,
                SessionLogEntry::Message {
                    id: Some("a1".to_string()),
                    role: MessageRole::Assistant,
                    content: MessageContent::Text("a1".to_string()),
                    timestamp: None,
                    fence_token: None,
                },
            ),
        ];
        let window = active_context_window(&effective_history);

        let user_indices = logical_indices_for_entry(51, &effective_history[0].1, &window);
        let assistant_indices = logical_indices_for_entry(51, &effective_history[2].1, &window);

        assert_eq!(user_indices, vec![0, 1]);
        assert_eq!(assistant_indices, vec![2]);
    }
    #[test]
    fn test_render_tool_results_entry() {
        use harnx_core::event::ToolEvent;
        use harnx_core::session::ToolOutput;

        let count = Arc::new(AtomicUsize::new(0));
        let sink = Arc::new(TestSink {
            count: Arc::clone(&count),
            events: Mutex::new(Vec::new()),
        });

        let entry = SessionLogEntry::ToolResults {
            handoff_selection: None,
            results: vec![ToolOutput {
                user_surfaces: Vec::new(),
                id: Some("test".to_string()),
                name: "echo".to_string(),
                output: serde_json::json!({"result": "ok"}),
                markdown: Some("rendered summary".to_string()),
                content: vec![],
                switch_agent: None,
                coalesce_key: None,
            }],
            timestamp: None,
        };
        let empty: Vec<(u64, SessionLogEntry)> = vec![];
        let window = active_context_window(&empty);
        render_log_entry_to_sink(
            &entry,
            0,
            &window,
            &ReplayRender::new(&HashMap::new(), &[]).entry(0),
            sink.clone(),
        );
        assert_eq!(count.load(Ordering::SeqCst), 1);
        let events = sink.events.lock().unwrap();
        assert_eq!(events.len(), 1);
        match &events[0] {
            AgentEvent::Tool(ToolEvent::Completed { markdown, .. }) => {
                assert_eq!(markdown.as_deref(), Some("rendered summary"));
            }
            other => panic!("expected Completed event, got {other:?}"),
        }
    }

    #[test]
    fn test_extract_final_response_ignores_stale_prior_turn_reply() {
        let entries = test_entries(&[
            (1, MessageRole::User, "old prompt"),
            (2, MessageRole::Assistant, "old"),
            (3, MessageRole::User, "new prompt"),
            (4, MessageRole::Assistant, "new"),
        ]);

        assert_eq!(
            NatsSession::extract_final_response(
                &entries,
                3,
                invocation_terminal_seq(&entries, 3).unwrap_or(u64::MAX)
            ),
            Some("new".to_string())
        );
    }

    #[test]
    fn test_extract_final_response_returns_none_without_new_assistant_reply() {
        let entries = test_entries(&[
            (1, MessageRole::User, "old prompt"),
            (2, MessageRole::Assistant, "old"),
            (3, MessageRole::User, "new prompt"),
        ]);

        assert_eq!(
            NatsSession::extract_final_response(
                &entries,
                3,
                invocation_terminal_seq(&entries, 3).unwrap_or(u64::MAX)
            ),
            None
        );
    }
}

#[cfg(test)]
#[path = "nats_session/event_isolation_tests.rs"]
mod event_isolation_tests;

#[cfg(test)]
#[path = "nats_session/interrupt_tests.rs"]
mod interrupt_tests;

#[cfg(test)]
#[path = "nats_session/invocation_terminal_seq_tests.rs"]
pub(crate) mod invocation_terminal_seq_tests;

#[cfg(test)]
#[path = "nats_session/steered_rows_tests.rs"]
mod steered_rows_tests;
