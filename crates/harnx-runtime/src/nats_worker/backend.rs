//! NATS session log backend for the async worker.

use super::tool_result_budget;
use crate::config::session::CompactionFence;
use crate::nats_lease::NatsSessionLease;
use crate::nats_metrics;
use anyhow::{Context, Result};
use async_nats::jetstream;
use harnx_core::execution_context::ExecutionContextObservation;
use std::sync::Arc;

/// Run an async NATS round trip from a blocking persistence callback without
/// wedging the Tokio worker thread it is on. The agent loop persists model and
/// tool output through deeply synchronous code, so the broker call has to be
/// handed to the runtime rather than awaited in place. The join handle is
/// owned, so dropping the waiter aborts the task instead of detaching
/// unfinished I/O.
///
/// The reply is read only while some worker polls the I/O driver, so avoid
/// calling this with a `GlobalConfig` guard held: a worker blocked waiting
/// for that guard is one that is not polling (see `config::lock`).
fn block_on_io<T: Send + 'static>(
    future: impl std::future::Future<Output = Result<T>> + Send + 'static,
) -> Result<T> {
    use tracing::Instrument;
    let task = tokio_util::task::AbortOnDropHandle::new(tokio::spawn(
        future.instrument(tracing::Span::current()),
    ));
    tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(task))?
}

/// What a sink's metadata methods return: the session's canonical metadata.
type MetadataFuture<'a> = std::pin::Pin<
    Box<
        dyn std::future::Future<
                Output = Result<Option<crate::nats_session_metadata::SessionMetadata>>,
            > + Send
            + 'a,
    >,
>;

const APPEND_ATTEMPTS: usize = 3;

const APPEND_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(50);

/// How many times a fenced append re-reads a moved tail before giving up.
/// Fenced appends from this process take turns (see [`wait_append_turn`]), so
/// only writers in other processes move the tail under a writer that holds
/// its turn: queued user input, and for wind-up another `Cancel`. A handful
/// of rounds is generous; the bound is there so a pathological writer cannot
/// livelock the worker.
const FENCED_APPEND_ATTEMPTS: usize = 8;

/// Wait for this process's turn to make a fenced append to `session_id`, and
/// hold it until the guard drops.
///
/// A tool round records each call's result as the call finishes, from its own
/// task, so a round of parallel calls makes a burst of fenced appends to one
/// session at once. Left to race, each append moves the tail every other one
/// expected and only one per round of the race gets through: in a round of a
/// dozen fast calls some writer loses more than [`FENCED_APPEND_ATTEMPTS`]
/// times and the turn fails with "session log tail kept moving". Every writer
/// in this process is on the same side, so they queue instead. The stream-tail
/// CAS still decides against writers in other processes.
///
/// The queue is keyed by session rather than held by a backend, because the
/// worker builds separate backends for one session in several places. Turns
/// are granted in arrival order.
async fn wait_append_turn(session_id: &str) -> tokio::sync::OwnedMutexGuard<()> {
    append_queue(session_id).lock_owned().await
}

/// A `Cancel` never waits its turn: it has to reach the log ahead of the work
/// it stops, not behind every result that work has queued. It competes through
/// the tail CAS instead, and the writer holding the turn finds it there and
/// stops.
async fn wait_append_turn_for(
    session_id: &str,
    entry: &harnx_core::session::SessionLogEntry,
) -> Option<tokio::sync::OwnedMutexGuard<()>> {
    if matches!(entry, harnx_core::session::SessionLogEntry::Cancel { .. }) {
        return None;
    }
    Some(wait_append_turn(session_id).await)
}

type AppendQueues = std::collections::HashMap<String, std::sync::Weak<tokio::sync::Mutex<()>>>;

static APPEND_QUEUES: std::sync::LazyLock<parking_lot::Mutex<AppendQueues>> =
    std::sync::LazyLock::new(Default::default);

fn append_queue(session_id: &str) -> Arc<tokio::sync::Mutex<()>> {
    let mut queues = APPEND_QUEUES.lock();
    let live = queues.get(session_id).and_then(std::sync::Weak::upgrade);
    live.unwrap_or_else(|| new_append_queue(&mut queues, session_id))
}

fn new_append_queue(queues: &mut AppendQueues, session_id: &str) -> Arc<tokio::sync::Mutex<()>> {
    // Nobody holds or awaits a turn on a dead entry; drop them here so the
    // map only grows with sessions in use.
    queues.retain(|_, queue| queue.strong_count() > 0);
    let queue = Arc::new(tokio::sync::Mutex::new(()));
    queues.insert(session_id.to_owned(), Arc::downgrade(&queue));
    queue
}

/// Writers holding or awaiting a turn on `session_id`'s queue, for tests that
/// need a writer to be waiting before they move the log under it.
#[cfg(test)]
pub(crate) fn append_turn_writers(session_id: &str) -> usize {
    APPEND_QUEUES
        .lock()
        .get(session_id)
        .map_or(0, std::sync::Weak::strong_count)
}

/// Hold `session_id`'s append turn until the guard drops.
#[cfg(test)]
pub(crate) async fn hold_append_turn(session_id: &str) -> tokio::sync::OwnedMutexGuard<()> {
    wait_append_turn(session_id).await
}

/// Which writer's conflict rule a fenced append follows.
#[derive(Clone, Copy)]
enum WriterRule {
    /// The turn's own writer. A newer `Cancel` has ended the turn, so its
    /// entry is abandoned rather than written behind the interruption.
    Turn,
    /// Wind-up of an interrupted turn. It is idempotent and owes the log a
    /// result either way, so it appends behind a second `Cancel` too.
    WindUp,
}

/// One fenced append: where the writer expects the log to end, which rule it
/// follows when something else got there first, and the identity JetStream
/// deduplicates the publish by.
struct FencedWrite {
    expected_tail: u64,
    rule: WriterRule,
    message_id: String,
}

/// The interrupted round a wind-up is closing out: the `Cancel` that ended it,
/// and where the writer expects the log to end.
pub(crate) struct WoundUpRound {
    pub cancel_seq: u64,
    pub expected_tail: u64,
}

impl WoundUpRound {
    /// The publish identity every worker winding this round up shares, so a
    /// replacement that takes over after a lease handover is deduplicated by
    /// the broker rather than appending a second answer to a round the log
    /// has already closed.
    fn message_id(&self, session_id: &str) -> String {
        format!("windup-{session_id}-{}", self.cancel_seq)
    }
}

/// A newer `Cancel` terminated the turn while its writer was appending.
/// Callers recognise it with `error.is::<TurnInterrupted>()` and stop writing
/// instead of replaying the entry behind the interruption.
#[derive(Debug)]
pub(crate) struct TurnInterrupted {
    pub cancel_seq: u64,
}

impl std::fmt::Display for TurnInterrupted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "turn interrupted by a Cancel at sequence {}",
            self.cancel_seq
        )
    }
}

impl std::error::Error for TurnInterrupted {}

/// Stamp `revision` onto whichever fence field the entry carries. `Cancel`,
/// `Error` and `TurnEnd` always carry one; `Message` and `ToolCalls` carry an
/// optional one; everything else is unfenced and left alone.
fn stamp_fence_token(
    entry: &harnx_core::session::SessionLogEntry,
    revision: u64,
) -> harnx_core::session::SessionLogEntry {
    use harnx_core::session::SessionLogEntry;
    let mut entry = entry.clone();
    match &mut entry {
        SessionLogEntry::Cancel { fence_token, .. }
        | SessionLogEntry::Error { fence_token, .. }
        | SessionLogEntry::TurnEnd { fence_token, .. } => *fence_token = revision,
        _ => entry.set_fence_token(revision),
    }
    entry
}

/// What a fenced append does after losing the tail race.
enum ConflictOutcome {
    /// This exact entry is already in the log at that sequence.
    AlreadyWritten(u64),
    /// Retry the append expecting this tail.
    Retry(u64),
}

// Timing preparation retains one candidate across append failures. Reuse its
// durable identity as the JetStream dedup ID too, without changing IDs for
// ordinary transcript writes or the interrupted-tool wind-up writer.
fn timing_append_message_id(entry: &harnx_core::session::SessionLogEntry) -> Option<String> {
    let harnx_core::session::SessionLogEntry::Message {
        id, role, content, ..
    } = entry
    else {
        return None;
    };
    (role.is_user() && harnx_core::timing_identity::is_timing_notice(&content.to_text()))
        .then(|| id.clone())
        .flatten()
}

/// Decide what a fenced append should do after losing the tail race, or refuse
/// to retry at all. `entries` is everything appended past the expected tail.
///
/// Only a `Cancel` is a reason not to retry, and only for the turn's own
/// writer: it ended the turn, so the entry is abandoned rather than written
/// behind the interruption. Everything else that can move the tail — input
/// queued behind the running turn, the control listener's HITL entries, a
/// sub-agent or handoff marker written through another handle on the same
/// lease — is a writer this worker appends in front of, not a rival.
fn resolve_conflict(
    entry: &harnx_core::session::SessionLogEntry,
    entries: &[(u64, harnx_core::session::SessionLogEntry)],
    rule: WriterRule,
) -> Result<ConflictOutcome> {
    use harnx_core::session::SessionLogEntry;
    let (tail, _) = entries
        .last()
        .context("session log rejected an append without a newer entry")?;
    for (seq, written) in entries {
        // Wind-up's whole output is this one entry, so finding the round
        // already answered is this same wind-up having got through: take that
        // sequence as our own rather than appending a duplicate.
        if matches!(rule, WriterRule::WindUp) && answers_the_same_calls(entry, written) {
            return Ok(ConflictOutcome::AlreadyWritten(*seq));
        }
        if matches!(rule, WriterRule::Turn) && matches!(written, SessionLogEntry::Cancel { .. }) {
            return Err(TurnInterrupted { cancel_seq: *seq }.into());
        }
    }
    Ok(ConflictOutcome::Retry(*tail))
}

/// Whether `written` already answers a call our wind-up entry is answering.
///
/// Two workers closing out the same interrupted round do NOT produce equal
/// entries: each stamps its own timestamp, and a reply that reached the
/// journal between them turns a placeholder into a real result. Whole-entry
/// equality therefore never recognised the other worker's `ToolResults`, and
/// the conflict fell through to a retry that appended a second answer for a
/// round the log had already closed. Answering any of the same calls is what
/// makes two entries the same wind-up.
fn answers_the_same_calls(
    entry: &harnx_core::session::SessionLogEntry,
    written: &harnx_core::session::SessionLogEntry,
) -> bool {
    use harnx_core::session::SessionLogEntry;
    let (
        SessionLogEntry::ToolResults { results: ours, .. },
        SessionLogEntry::ToolResults {
            results: theirs, ..
        },
    ) = (entry, written)
    else {
        return false;
    };
    ours.iter()
        .any(|ours| ours.id.is_some() && theirs.iter().any(|theirs| theirs.id == ours.id))
}

enum MetadataReplacement {
    Overrides(crate::nats_session_metadata::SessionOverrides),
    Override(crate::nats_session_metadata::SessionOverrideUpdate),
    Variables(harnx_core::agent_config::AgentVariables),
}

struct TitleUpdate<'a> {
    title: &'a str,
    manual: bool,
    tokens: usize,
}

impl MetadataReplacement {
    fn apply(&self, metadata: &mut crate::nats_session_metadata::SessionMetadata) {
        match self {
            Self::Overrides(overrides) => metadata.overrides = overrides.clone(),
            Self::Override(update) => update.apply(&mut metadata.overrides),
            Self::Variables(variables) => metadata.variables = variables.clone(),
        }
    }
}

/// NATS session log backend for the async worker.
///
/// Wraps `NatsSessionLog` and provides blocking entrypoints for the sync
/// persistence path used by `run_agent_loop`.
#[derive(Clone)]
pub struct NatsSessionLogBackend {
    jetstream: jetstream::Context,
    session_id: String,
    replicas: usize,
    /// Optional observer of the latest durable append sequence. When set, every
    /// successful append advances it via `fetch_max`, so the live-event fan-out
    /// sink (P4.1) can stamp advisories with an up-to-date `after_seq` during
    /// multi-step turns WITHOUT a per-event JetStream query.
    after_seq_observer: Option<Arc<std::sync::atomic::AtomicU64>>,
    metadata_store: Option<crate::nats_session_metadata::SessionMetadataStore>,
}

fn append_compaction_marker_blocking(
    backend: &NatsSessionLogBackend,
    entry: &harnx_core::session::SessionLogEntry,
    fence: &CompactionFence,
    lease: Option<&Arc<NatsSessionLease>>,
) -> Result<u64> {
    let backend = backend.clone();
    let entry = entry.clone();
    let lease = lease.cloned();
    let fence = fence.clone();
    block_on_io(async move {
        // Compaction modifies an existing transcript. Checking its suffix
        // or confirming a marker must never recreate a removed stream.
        let log = crate::nats_session_log::NatsSessionLog::new(
            backend.jetstream.clone(),
            backend.session_id.clone(),
        );
        if fence.checked_through != fence.expected_tail {
            fence.validate_suffix(&log.load_events_after_async(fence.checked_through).await?)?;
        }
        let _turn = wait_append_turn_for(backend.session_id(), &entry).await;
        if let Some(lease) = &lease {
            backend.ensure_lease_held(lease, &entry)?;
        }
        let seq =
            crate::nats_session_log::append_compaction_marker(&log, &entry, fence.expected_tail)
                .await?;
        backend.observe_append(seq);
        Ok(seq)
    })
}

impl crate::config::session::SessionAppendSink for NatsSessionLogBackend {
    fn append(&self, entry: &harnx_core::session::SessionLogEntry) -> Result<u64> {
        self.append_event_blocking(entry)
    }

    fn append_compaction_marker(
        &self,
        entry: &harnx_core::session::SessionLogEntry,
        fence: &CompactionFence,
    ) -> Result<u64> {
        append_compaction_marker_blocking(self, entry, fence, None)
    }

    fn failure_is_fatal(&self) -> bool {
        true
    }

    fn persist_title(&self, title: &str, manual: bool, tokens: usize) -> Result<()> {
        self.persist_title_blocking(
            TitleUpdate {
                title,
                manual,
                tokens,
            },
            None,
        )
    }

    fn persist_overrides(
        &self,
        overrides: &crate::nats_session_metadata::SessionOverrides,
    ) -> Result<()> {
        self.persist_metadata_blocking(MetadataReplacement::Overrides(overrides.clone()), None)
    }

    fn persist_override(
        &self,
        update: &crate::nats_session_metadata::SessionOverrideUpdate,
    ) -> Result<()> {
        self.persist_metadata_blocking(MetadataReplacement::Override(update.clone()), None)
    }

    fn persist_variables(
        &self,
        variables: &harnx_core::agent_config::AgentVariables,
    ) -> Result<()> {
        self.persist_metadata_blocking(MetadataReplacement::Variables(variables.clone()), None)
    }

    fn persist_execution_contexts<'a>(
        &'a self,
        observations: &'a [ExecutionContextObservation],
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(async move {
            self.persist_execution_contexts_async(observations, None)
                .await
        })
    }

    fn load_overrides(&self) -> Result<Option<crate::nats_session_metadata::SessionOverrides>> {
        self.load_overrides_blocking()
    }

    fn load_metadata(&self) -> MetadataFuture<'_> {
        Box::pin(self.load_metadata_async())
    }

    fn persist_session_properties<'a>(
        &'a self,
        update: &'a crate::nats_session_metadata::SessionPropertiesUpdate,
    ) -> MetadataFuture<'a> {
        Box::pin(self.persist_session_properties_async(update, None))
    }
}

/// Worker sink bound to one lease owner.
///
/// Every append stamps the lease's revision where supported and is refused
/// locally once `lease.is_held()` flips to false; the broker checks only the
/// session log's expected tail (`append_fenced`), not current lease ownership,
/// so a stalled worker that resumes before detecting lease loss can still write
/// after takeover.
///
/// HITL also retains the expected stream tail used to derive the decision. A
/// conditional append that loses forces re-derivation. The continuation
/// still revalidates lease ownership immediately before approved tool dispatch.
#[derive(Clone)]
pub struct FencedSessionLogSink {
    backend: NatsSessionLogBackend,
    lease: Arc<NatsSessionLease>,
}

impl FencedSessionLogSink {
    pub fn new(backend: NatsSessionLogBackend, lease: Arc<NatsSessionLease>) -> Self {
        Self { backend, lease }
    }

    pub fn with_metadata_store(
        mut self,
        store: Option<crate::nats_session_metadata::SessionMetadataStore>,
    ) -> Self {
        self.backend = self.backend.with_metadata_store(store);
        self
    }

    /// Append one HITL control entry only if the session log tail still matches
    /// the snapshot used to derive it. `None` means another writer advanced the
    /// stream and won the race.
    pub async fn append_hitl_event_cas(
        &self,
        entry: &harnx_core::session::SessionLogEntry,
        expected_last_sequence: u64,
    ) -> Result<Option<u64>> {
        let fenced = self.fenced_entry(entry);
        self.backend
            .append_event_with_expected_last_sequence_and_lease(
                &fenced,
                expected_last_sequence,
                &self.lease,
            )
            .await
    }

    fn fenced_entry(
        &self,
        entry: &harnx_core::session::SessionLogEntry,
    ) -> harnx_core::session::SessionLogEntry {
        stamp_fence_token(entry, self.lease.fence_token())
    }

    fn persist_metadata(&self, replacement: MetadataReplacement) -> Result<()> {
        anyhow::ensure!(
            self.lease.is_held(),
            "session lease lost before metadata update"
        );
        self.backend
            .persist_metadata_blocking(replacement, Some(self.lease.fence_token()))
    }
}

impl crate::config::session::SessionAppendSink for FencedSessionLogSink {
    fn interaction_session(
        &self,
    ) -> Option<crate::interaction_checkpoint::live::InteractionSession> {
        Some(
            crate::interaction_checkpoint::live::InteractionSession::new(
                self.backend.clone(),
                self.lease.clone(),
                self.backend.replicas,
            ),
        )
    }

    fn append(&self, entry: &harnx_core::session::SessionLogEntry) -> Result<u64> {
        let fenced = self.fenced_entry(entry);
        self.backend
            .append_event_blocking_with_lease(&fenced, Some(&self.lease))
    }

    fn append_compaction_marker(
        &self,
        entry: &harnx_core::session::SessionLogEntry,
        fence: &CompactionFence,
    ) -> Result<u64> {
        append_compaction_marker_blocking(&self.backend, entry, fence, Some(&self.lease))
    }

    fn failure_is_fatal(&self) -> bool {
        true
    }

    fn persist_title(&self, title: &str, manual: bool, tokens: usize) -> Result<()> {
        anyhow::ensure!(
            self.lease.is_held(),
            "session lease lost before title update"
        );
        self.backend.persist_title_blocking(
            TitleUpdate {
                title,
                manual,
                tokens,
            },
            Some(self.lease.fence_token()),
        )
    }

    fn persist_overrides(
        &self,
        overrides: &crate::nats_session_metadata::SessionOverrides,
    ) -> Result<()> {
        self.persist_metadata(MetadataReplacement::Overrides(overrides.clone()))
    }

    fn persist_override(
        &self,
        update: &crate::nats_session_metadata::SessionOverrideUpdate,
    ) -> Result<()> {
        self.persist_metadata(MetadataReplacement::Override(update.clone()))
    }

    fn persist_variables(
        &self,
        variables: &harnx_core::agent_config::AgentVariables,
    ) -> Result<()> {
        self.persist_metadata(MetadataReplacement::Variables(variables.clone()))
    }

    fn persist_execution_contexts<'a>(
        &'a self,
        observations: &'a [ExecutionContextObservation],
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(async move {
            anyhow::ensure!(
                self.lease.is_held(),
                "session lease lost before execution-context update"
            );
            self.backend
                .persist_execution_contexts_async(observations, Some(self.lease.fence_token()))
                .await
        })
    }

    fn load_overrides(&self) -> Result<Option<crate::nats_session_metadata::SessionOverrides>> {
        self.backend.load_overrides_blocking()
    }

    fn load_metadata(&self) -> MetadataFuture<'_> {
        Box::pin(self.backend.load_metadata_async())
    }

    fn persist_session_properties<'a>(
        &'a self,
        update: &'a crate::nats_session_metadata::SessionPropertiesUpdate,
    ) -> MetadataFuture<'a> {
        Box::pin(async move {
            anyhow::ensure!(
                self.lease.is_held(),
                "session lease lost before session property update"
            );
            self.backend
                .persist_session_properties_async(update, Some(self.lease.fence_token()))
                .await
        })
    }
}

impl NatsSessionLogBackend {
    pub fn new(
        jetstream: jetstream::Context,
        session_id: impl Into<String>,
        replicas: usize,
    ) -> Self {
        Self {
            jetstream,
            session_id: session_id.into(),
            replicas,
            after_seq_observer: None,
            metadata_store: None,
        }
    }

    pub fn jetstream(&self) -> jetstream::Context {
        self.jetstream.clone()
    }

    /// Attach an observer that tracks the latest durable append sequence
    /// (advanced via `fetch_max` on every successful append). Used to keep the
    /// P4.1 live-event sink's `after_seq` current during multi-step turns.
    pub fn with_after_seq_observer(mut self, observer: Arc<std::sync::atomic::AtomicU64>) -> Self {
        self.after_seq_observer = Some(observer);
        self
    }

    pub fn with_metadata_store(
        mut self,
        store: Option<crate::nats_session_metadata::SessionMetadataStore>,
    ) -> Self {
        self.metadata_store = store;
        self
    }

    fn metadata_store(&self) -> Result<&crate::nats_session_metadata::SessionMetadataStore> {
        self.metadata_store
            .as_ref()
            .context("canonical session metadata store is not attached")
    }

    /// Returns the metadata store if attached, for optional access without error propagation.
    pub fn metadata_store_opt(
        &self,
    ) -> Option<&crate::nats_session_metadata::SessionMetadataStore> {
        self.metadata_store.as_ref()
    }

    /// The owner that oversized `ToolResults` outputs are retained for while
    /// bounding an entry against the broker's payload ceiling. Derived from
    /// the session's canonical metadata; `None` degrades without retention.
    async fn attachment_owner(&self) -> Option<harnx_core::cid_url::SessionRef> {
        let store = self.metadata_store.as_ref().cloned()?;
        let record = match store.get(&self.session_id).await {
            Ok(record) => record?,
            Err(error) => {
                warn!(
                    "failed to read tool result attachment owner: session_id={} error={error:#}",
                    self.session_id
                );
                return None;
            }
        };
        let metadata = &record.metadata;
        harnx_core::cid_url::SessionRef::new(
            metadata.agent.name().map(str::to_string),
            metadata.session_id.clone(),
        )
        .ok()
    }

    /// Bound an entry against the broker's payload ceiling before it is
    /// serialized and published (#2555). An oversized `ToolResults` round
    /// degrades its biggest outputs into recoverable size errors that retain
    /// the originals as `cid:media:` attachments; everything else passes
    /// through so a rejection keeps its typed broker cause.
    async fn bounded_entry<'a>(
        &self,
        entry: &'a harnx_core::session::SessionLogEntry,
    ) -> Result<std::borrow::Cow<'a, harnx_core::session::SessionLogEntry>> {
        // The owner lookup is a KV read, so only pay it once an entry really
        // has to be degraded; fitting entries never need an owner.
        if tool_result_budget::entry_fits(&self.jetstream, entry)? {
            // ToolResults serialize here for measurement and again at publish.
            // Keep this bound independent of the append/fence serialization API.
            return Ok(std::borrow::Cow::Borrowed(entry));
        }
        let owner = self.attachment_owner().await;
        tool_result_budget::ToolResultsBudget::new(&self.jetstream, owner, self.replicas)
            .bound(entry)
            .await
            .map(std::borrow::Cow::Owned)
    }

    fn patch_metadata_blocking<F>(&self, fence_token: Option<u64>, patch: F) -> Result<()>
    where
        F: FnMut(&mut crate::nats_session_metadata::SessionMetadata) -> Result<()>,
    {
        let store = self.metadata_store()?.clone();
        let session_id = self.session_id.clone();
        tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(async move {
                if let Some(fence_token) = fence_token {
                    store
                        .patch_with_fence(&session_id, fence_token, patch)
                        .await
                } else {
                    store.patch(&session_id, patch).await
                }
            })
        })?;
        Ok(())
    }

    fn persist_title_blocking(
        &self,
        update: TitleUpdate<'_>,
        fence_token: Option<u64>,
    ) -> Result<()> {
        let title = update.title.to_string();
        self.patch_metadata_blocking(fence_token, move |metadata| {
            metadata.title.value = Some(title.clone());
            metadata.title.manual = update.manual;
            metadata.title.last_updated_tokens = update.tokens;
            Ok(())
        })
    }

    fn persist_metadata_blocking(
        &self,
        replacement: MetadataReplacement,
        fence_token: Option<u64>,
    ) -> Result<()> {
        self.patch_metadata_blocking(fence_token, move |metadata| {
            replacement.apply(metadata);
            Ok(())
        })
    }

    fn load_overrides_blocking(
        &self,
    ) -> Result<Option<crate::nats_session_metadata::SessionOverrides>> {
        let Some(store) = self.metadata_store.as_ref().cloned() else {
            return Ok(None);
        };
        let session_id = self.session_id.clone();
        let record = tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(store.get(&session_id))
        })?
        .with_context(|| format!("canonical session metadata '{session_id}' not found"))?;
        Ok(Some(record.metadata.overrides))
    }

    async fn persist_execution_contexts_async(
        &self,
        observations: &[ExecutionContextObservation],
        fence_token: Option<u64>,
    ) -> Result<()> {
        let store = self.metadata_store()?;
        if let Some(fence_token) = fence_token {
            store
                .merge_execution_contexts_with_fence(&self.session_id, fence_token, observations)
                .await?;
        } else {
            store
                .merge_execution_contexts(&self.session_id, observations)
                .await?;
        }
        Ok(())
    }

    async fn load_metadata_async(
        &self,
    ) -> Result<Option<crate::nats_session_metadata::SessionMetadata>> {
        let record = self.metadata_store()?.get(&self.session_id).await?;
        Ok(record.map(|record| record.metadata))
    }

    async fn persist_session_properties_async(
        &self,
        update: &crate::nats_session_metadata::SessionPropertiesUpdate,
        fence_token: Option<u64>,
    ) -> Result<Option<crate::nats_session_metadata::SessionMetadata>> {
        let record = self
            .metadata_store()?
            .update_session_properties(&self.session_id, update, fence_token)
            .await?;
        Ok(Some(record.metadata))
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Reconcile attention sequence from the log.
    ///
    /// CAS-bumps `last_attention_seq = max(current, derive_attention_seq(entries))`.
    /// Idempotent; only writes/publishes on change. Used to repair lost bumps.
    pub async fn reconcile_attention_from_log(
        &self,
        entries: &[(u64, harnx_core::session::SessionLogEntry)],
    ) -> Result<()> {
        let Some(store) = self.metadata_store.as_ref().cloned() else {
            // No metadata store attached - nothing to reconcile
            return Ok(());
        };
        let attention_seq = super::agent_loop::derive_attention_seq(entries);
        if attention_seq == 0 {
            // No attention-producing entries
            return Ok(());
        }
        if let Err(error) = store.bump_attention(&self.session_id, attention_seq).await {
            log::warn!(
                "failed to reconcile attention seq from log: session_id={} seq={} error={error:#}",
                self.session_id,
                attention_seq
            );
        }
        Ok(())
    }

    /// Append an entry.
    ///
    /// Prefer this over [`Self::append_event_blocking`] wherever the caller is
    /// already async.
    pub async fn append_event(&self, entry: &harnx_core::session::SessionLogEntry) -> Result<u64> {
        self.append_event_with_lease(entry, None).await
    }

    /// Persist failures without creating a stream when canonical metadata is
    /// unavailable. An existing transcript may still need its terminal error.
    pub(super) async fn append_event_existing(
        &self,
        entry: &harnx_core::session::SessionLogEntry,
    ) -> Result<u64> {
        let log = crate::nats_session_log::NatsSessionLog::new(
            self.jetstream.clone(),
            self.session_id.clone(),
        );
        self.append_unfenced_entry(&log, entry).await
    }

    pub(crate) async fn append_event_with_expected_last_sequence_and_lease(
        &self,
        entry: &harnx_core::session::SessionLogEntry,
        expected_last_sequence: u64,
        lease: &NatsSessionLease,
    ) -> Result<Option<u64>> {
        let entry = self.bounded_entry(entry).await?;
        let log = crate::nats_session_log::NatsSessionLog::new_with_replicas(
            self.jetstream.clone(),
            self.session_id.clone(),
            self.replicas,
        );
        self.ensure_lease_held(lease, &entry)?;
        let seq = match log
            .append_fenced(
                &entry,
                expected_last_sequence,
                &uuid::Uuid::new_v4().to_string(),
            )
            .await?
        {
            crate::nats_session_log::FencedAppend::Appended(seq) => Some(seq),
            crate::nats_session_log::FencedAppend::Conflict { .. } => None,
        };
        if let Some(seq) = seq {
            self.observe_append(seq);
        }
        Ok(seq)
    }

    /// Append one entry at `expected_tail` under the turn writer's rule: a
    /// newer `Cancel` ends the turn, so the entry is abandoned with a
    /// [`TurnInterrupted`] error rather than written behind the interruption.
    pub(crate) async fn append_event_fenced_with_lease(
        &self,
        entry: &harnx_core::session::SessionLogEntry,
        lease: &NatsSessionLease,
        expected_tail: u64,
    ) -> Result<u64> {
        self.append_under_writer_rule(
            entry,
            lease,
            FencedWrite {
                expected_tail,
                rule: WriterRule::Turn,
                message_id: timing_append_message_id(entry)
                    .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
            },
        )
        .await
    }

    /// Append the wind-up of an interrupted turn. Unlike a turn's own writer
    /// it keeps going past another `Cancel`: the log still owes the
    /// interrupted calls a result.
    pub(crate) async fn append_wind_up_fenced_with_lease(
        &self,
        entry: &harnx_core::session::SessionLogEntry,
        lease: &NatsSessionLease,
        round: WoundUpRound,
    ) -> Result<u64> {
        self.append_under_writer_rule(
            entry,
            lease,
            FencedWrite {
                expected_tail: round.expected_tail,
                rule: WriterRule::WindUp,
                message_id: round.message_id(&self.session_id),
            },
        )
        .await
    }

    /// Append one entry under the turn writer's rule at the tail the log has
    /// now, and only if the broker still confirms the lease once this
    /// writer's turn comes.
    ///
    /// The tail is read before queuing, not once the turn comes: a `Cancel`
    /// that lands while this writer waits has to reach `resolve_conflict` as
    /// an entry past the expected tail, not be absorbed into it. Writers
    /// queued ahead cost one conflict each for the same reason. The lease is
    /// confirmed after the wait, because it can lapse during one and the
    /// local flag only learns that when the renewal task next runs.
    pub(crate) async fn append_event_fenced_with_revalidated_lease(
        &self,
        entry: &harnx_core::session::SessionLogEntry,
        lease: &NatsSessionLease,
    ) -> Result<u64> {
        let message_id =
            timing_append_message_id(entry).unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let (entry, log) = self.prepare_fenced_append(entry, lease).await?;
        // The tail read can create the stream, so a writer that is already
        // fenced out must not get that far: it would bring back a session
        // stream that cleanup removed after the lease moved on.
        self.ensure_lease_held(lease, &entry)?;
        let expected_tail = log.last_entry_async().await?.map_or(0, |(seq, _)| seq);
        let _turn = wait_append_turn_for(&self.session_id, &entry).await;
        anyhow::ensure!(
            lease.revalidate_ownership().await?,
            "session lease lost before interaction append"
        );
        self.append_in_turn(
            &log,
            &entry,
            lease,
            FencedWrite {
                expected_tail,
                rule: WriterRule::Turn,
                message_id,
            },
        )
        .await
    }

    async fn append_under_writer_rule(
        &self,
        entry: &harnx_core::session::SessionLogEntry,
        lease: &NatsSessionLease,
        write: FencedWrite,
    ) -> Result<u64> {
        let (entry, log) = self.prepare_fenced_append(entry, lease).await?;
        let _turn = wait_append_turn_for(&self.session_id, &entry).await;
        self.append_in_turn(&log, &entry, lease, write).await
    }

    /// Bound and stamp the entry before taking a turn, so a writer that
    /// externalizes a large result doesn't hold up the others while it does.
    async fn prepare_fenced_append(
        &self,
        entry: &harnx_core::session::SessionLogEntry,
        lease: &NatsSessionLease,
    ) -> Result<(
        harnx_core::session::SessionLogEntry,
        crate::nats_session_log::NatsSessionLog,
    )> {
        let entry = self.bounded_entry(entry).await?;
        let entry = stamp_fence_token(&entry, lease.fence_token());
        let log = crate::nats_session_log::NatsSessionLog::new_with_replicas(
            self.jetstream.clone(),
            self.session_id.clone(),
            self.replicas,
        );
        Ok((entry, log))
    }

    /// The CAS loop of a fenced append. Call it only while holding this
    /// session's append turn, or for a `Cancel`, which never queues.
    async fn append_in_turn(
        &self,
        log: &crate::nats_session_log::NatsSessionLog,
        entry: &harnx_core::session::SessionLogEntry,
        lease: &NatsSessionLease,
        mut write: FencedWrite,
    ) -> Result<u64> {
        // One message id for every attempt: a publish rejected for the wrong
        // tail never enters the dedupe window, while one whose ack was lost
        // is recognised as itself instead of appended a second time.
        for _ in 0..FENCED_APPEND_ATTEMPTS {
            // Every round is a fresh write decision made against a tail this
            // worker has just re-read, and the lease can have gone in the
            // meantime — checking only on the way in would let a worker that
            // was fenced out mid-retry append under a token it no longer holds.
            self.ensure_lease_held(lease, entry)?;
            match log
                .append_fenced(entry, write.expected_tail, &write.message_id)
                .await?
            {
                crate::nats_session_log::FencedAppend::Appended(seq) => {
                    self.observe_append(seq);
                    return Ok(seq);
                }
                crate::nats_session_log::FencedAppend::Conflict { entries } => {
                    match resolve_conflict(entry, &entries, write.rule)? {
                        ConflictOutcome::AlreadyWritten(seq) => {
                            self.observe_append(seq);
                            return Ok(seq);
                        }
                        ConflictOutcome::Retry(tail) => write.expected_tail = tail,
                    }
                }
            }
        }
        anyhow::bail!(
            "session log tail kept moving while appending: session_id={} entry_type={}",
            self.session_id,
            crate::session_history::entry_type(entry)
        )
    }

    fn ensure_lease_held(
        &self,
        lease: &NatsSessionLease,
        entry: &harnx_core::session::SessionLogEntry,
    ) -> Result<()> {
        if lease.is_held() {
            return Ok(());
        }
        nats_metrics::fenced_write_rejected();
        warn!(
            "fenced write rejected: session_id={} worker_id={} revision={} entry_type={}",
            self.session_id(),
            lease.worker_id(),
            lease.fence_token(),
            crate::session_history::entry_type(entry)
        );
        anyhow::bail!("refusing worker-originated append: session lease not held (fenced out)")
    }

    /// A lease-holding writer appends under the turn writer's rule, so a
    /// `Cancel` that ended the turn stops the entry instead of letting it land
    /// behind the interruption. The expected tail comes from the shared
    /// `after_seq_observer` when this worker has already written something this
    /// activation, and otherwise from a tail read.
    async fn append_event_with_lease(
        &self,
        entry: &harnx_core::session::SessionLogEntry,
        lease: Option<&NatsSessionLease>,
    ) -> Result<u64> {
        let log = crate::nats_session_log::NatsSessionLog::new_with_replicas(
            self.jetstream.clone(),
            self.session_id.clone(),
            self.replicas,
        );
        let Some(lease) = lease else {
            return self.append_unfenced_entry(&log, entry).await;
        };
        self.ensure_lease_held(lease, entry)?;
        let expected_tail = match self.observed_append_seq() {
            Some(seq) => seq,
            // No observer: this backend has no memory of where the turn last
            // left the log, so the current tail is the best expectation it can
            // form. A `Cancel` that lands after this read still stops the
            // append, through the retry that reads the conflict.
            None => log.last_entry_async().await?.map_or(0, |(seq, _)| seq),
        };
        self.append_event_fenced_with_lease(entry, lease, expected_tail)
            .await
    }

    /// Append without a lease: no turn owns this session in this process, so
    /// there is no tail to fence against. Used by direct `run_agent_loop`
    /// callers that persist through the backend rather than a worker lease.
    async fn append_unfenced_entry(
        &self,
        log: &crate::nats_session_log::NatsSessionLog,
        entry: &harnx_core::session::SessionLogEntry,
    ) -> Result<u64> {
        let entry = self.bounded_entry(entry).await?;
        let message_id =
            timing_append_message_id(&entry).unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let mut last_error = None;
        let mut appended_seq = None;
        for attempt in 1..=APPEND_ATTEMPTS {
            match log
                .append_event_with_message_id_async(&entry, message_id.clone())
                .await
            {
                Ok(seq) => {
                    appended_seq = Some(seq);
                    break;
                }
                Err(error) => {
                    if attempt < APPEND_ATTEMPTS {
                        warn!(
                            "retrying session append: session_id={} entry_type={} attempt={}/{} error={error:#}",
                            self.session_id(),
                            crate::session_history::entry_type(&entry),
                            attempt,
                            APPEND_ATTEMPTS,
                        );
                    }
                    last_error = Some(error);
                    if attempt < APPEND_ATTEMPTS {
                        tokio::time::sleep(APPEND_RETRY_DELAY).await;
                    }
                }
            }
        }
        let seq = appended_seq.ok_or_else(|| {
            last_error.expect("at least one NATS append attempt must record an error")
        })?;
        self.observe_append(seq);
        Ok(seq)
    }

    /// Append an entry, blocking on the async NATS call.
    ///
    /// Must be called from within a Tokio multi-threaded runtime.
    /// Uses `tokio::task::block_in_place` to escape the async context.
    pub fn append_event_blocking(
        &self,
        entry: &harnx_core::session::SessionLogEntry,
    ) -> Result<u64> {
        self.append_event_blocking_with_lease(entry, None)
    }

    fn append_event_blocking_with_lease(
        &self,
        entry: &harnx_core::session::SessionLogEntry,
        lease: Option<&Arc<NatsSessionLease>>,
    ) -> Result<u64> {
        if let Some(lease) = lease {
            self.ensure_lease_held(lease, entry)?;
        }
        let backend = self.clone();
        let entry = entry.clone();
        let lease = lease.cloned();
        block_on_io(async move {
            backend
                .append_event_with_lease(&entry, lease.as_deref())
                .await
        })
    }

    /// Advance the P4.1 fan-out `after_seq` so subsequent advisories in this
    /// (possibly multi-step) turn carry an up-to-date durable sequence.
    fn observe_append(&self, seq: u64) {
        if let Some(observer) = &self.after_seq_observer {
            observer.fetch_max(seq, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// The tail this worker last observed: seeded at activation from the
    /// stream and advanced by every append it makes. `None` when no observer
    /// is attached, which is not the same as an observer reading zero.
    fn observed_append_seq(&self) -> Option<u64> {
        self.after_seq_observer
            .as_ref()
            .map(|observer| observer.load(std::sync::atomic::Ordering::Relaxed))
    }

    /// Load all events, blocking on async NATS reads.
    pub fn load_events_blocking(&self) -> Result<Vec<(u64, harnx_core::session::SessionLogEntry)>> {
        let log = crate::nats_session_log::NatsSessionLog::new_with_replicas(
            self.jetstream.clone(),
            self.session_id.clone(),
            self.replicas,
        );
        tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(log.load_events_async())
        })
    }

    /// Load all events with read-your-writes consistency: wait (bounded) until
    /// the stream reflects at least the worker's latest durable append before
    /// reading. Uses the shared `after_seq_observer` high-water mark when set;
    /// falls back to a plain load otherwise. Used by the end-of-turn drain
    /// re-read so the worker sees its own just-written completion boundary and
    /// does not re-fold already-answered messages.
    pub async fn load_events_consistent_async(
        &self,
    ) -> Result<Vec<(u64, harnx_core::session::SessionLogEntry)>> {
        let min_seq = self
            .after_seq_observer
            .as_ref()
            .map(|o| o.load(std::sync::atomic::Ordering::Relaxed))
            .unwrap_or(0);
        let log = crate::nats_session_log::NatsSessionLog::new_with_replicas(
            self.jetstream.clone(),
            self.session_id.clone(),
            self.replicas,
        );
        log.load_events_at_least_async(min_seq).await
    }

    pub async fn load_events_latest_async(
        &self,
    ) -> Result<Vec<(u64, harnx_core::session::SessionLogEntry)>> {
        let log = crate::nats_session_log::NatsSessionLog::new_with_replicas(
            self.jetstream.clone(),
            self.session_id.clone(),
            self.replicas,
        );
        log.load_events_latest_async().await
    }

    pub async fn last_entry_async(
        &self,
    ) -> Result<Option<(u64, harnx_core::session::SessionLogEntry)>> {
        let log = crate::nats_session_log::NatsSessionLog::new(
            self.jetstream.clone(),
            self.session_id.clone(),
        );
        log.last_entry_async().await
    }
}

#[cfg(test)]
pub(crate) async fn test_session_authority(
    jetstream: &jetstream::Context,
    session_id: &str,
    store: &crate::nats_session_metadata::SessionMetadataStore,
) -> Arc<NatsSessionLease> {
    use crate::nats_lease::{NatsLeaseAcquireParams, NatsLeaseConfig};
    let lease = NatsSessionLease::acquire(NatsLeaseAcquireParams {
        jetstream: jetstream.clone(),
        session_id,
        worker_id: "test-worker".to_string(),
        generation: 1,
        config: NatsLeaseConfig {
            ttl: std::time::Duration::from_secs(5),
            renew_interval: std::time::Duration::from_millis(500),
            replicas: 1,
            ..Default::default()
        },
        session_metadata: Some(store.clone()),
    })
    .await
    .unwrap()
    .expect("lease should be acquired");
    Arc::new(lease)
}

#[cfg(test)]
mod tests {
    use super::*;
    use harnx_core::session::{SessionLogEntry, ToolOutput};

    fn results(ids: &[&str], stamp: i64) -> SessionLogEntry {
        SessionLogEntry::ToolResults {
            handoff_selection: None,
            results: ids
                .iter()
                .map(|id| ToolOutput {
                    user_surfaces: Vec::new(),
                    id: Some((*id).to_string()),
                    name: "probe".into(),
                    output: serde_json::json!({"stamp": stamp}),
                    markdown: None,
                    content: Vec::new(),
                    switch_agent: None,
                    coalesce_key: None,
                })
                .collect(),
            timestamp: chrono::DateTime::from_timestamp(stamp, 0),
        }
    }

    /// Two workers closing out the same interrupted round never write the
    /// same bytes: each stamps its own timestamp, and a reply that reached the
    /// journal in between turns a placeholder into a real result. The round is
    /// still answered, so the second one adopts that sequence instead of
    /// appending a second answer behind it.
    #[test]
    fn a_wind_up_recognises_another_workers_answer_to_its_round() {
        let outcome = resolve_conflict(
            &results(&["c1", "c2"], 200),
            &[(9, results(&["c1", "c2"], 100))],
            WriterRule::WindUp,
        )
        .expect("a wind-up never refuses to resolve a conflict");
        assert!(
            matches!(outcome, ConflictOutcome::AlreadyWritten(9)),
            "the round is answered at sequence 9"
        );
    }

    /// Results for some other round are ordinary tail movement: the wind-up
    /// still owes its own calls an answer and appends in front of them.
    #[test]
    fn a_wind_up_appends_in_front_of_results_for_another_round() {
        let outcome = resolve_conflict(
            &results(&["c1"], 200),
            &[(9, results(&["other-round-call"], 100))],
            WriterRule::WindUp,
        )
        .expect("a wind-up never refuses to resolve a conflict");
        assert!(
            matches!(outcome, ConflictOutcome::Retry(9)),
            "nothing here answers this wind-up's calls"
        );
    }
}

#[cfg(test)]
mod timing_append_tests {
    use super::timing_append_message_id;
    use harnx_core::message::{MessageContent, MessageRole};
    use harnx_core::session::SessionLogEntry;
    use harnx_core::timing_identity::{TimingReceipt, TIMING_HEADER};

    #[test]
    fn timing_append_reuses_stable_id_only_for_valid_user_receipts() {
        let receipt = TimingReceipt::initial(chrono::Utc::now(), "invocation".into());
        let mut entry = SessionLogEntry::Message {
            id: Some("timing-receipt-id".into()),
            role: MessageRole::User,
            content: MessageContent::Text(format!("{TIMING_HEADER}{}", receipt.to_json())),
            timestamp: None,
            fence_token: None,
        };
        assert_eq!(
            timing_append_message_id(&entry).as_deref(),
            Some("timing-receipt-id")
        );
        if let SessionLogEntry::Message { role, .. } = &mut entry {
            *role = MessageRole::Assistant;
        }
        assert_eq!(timing_append_message_id(&entry), None);
        if let SessionLogEntry::Message { role, content, .. } = &mut entry {
            *role = MessageRole::User;
            *content = MessageContent::Text(format!("{TIMING_HEADER}explain this prefix"));
        }
        assert_eq!(
            timing_append_message_id(&entry),
            None,
            "real prompts keep existing append IDs"
        );
    }
}
