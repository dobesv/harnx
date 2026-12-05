//! P4.1: Live event fan-out from worker to clients.
//!
//! The worker forwards its live `AgentEvent` stream (text chunks, tool progress,
//! status) to a non-durable NATS fan-out subject `sessions.{session_id}.events`.
//! Multiple clients can attach to one session: each replays the durable log tail
//! for history, then subscribes to live events — gap-free and dup-free.
//!
//! ## Durable vs advisory contract
//!
//! - DURABLE (JetStream session log, authoritative): UserMessage, AssistantMessage,
//!   ToolCalls, ToolResults, TurnEnd, Error, Cancel. Reconstructable via
//!   NatsSessionLog + reconstruct_state.
//! - ADVISORY (fan-out `sessions.{id}.events` only, non-durable, lossy-OK): streaming token
//!   deltas (ModelEvent::MessageChunk/ThoughtChunk), thinking/status indicators,
//!   tool-progress chunks. NEVER authoritative; safe to miss.
//! - Each advisory message carries `after_seq: u64` = the session-log stream's last_seq
//!   at emit time, enabling gap-free client attach.

use anyhow::Result;
use async_nats::jetstream;
use harnx_core::event::{AgentEvent, AgentEventSink};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

mod isolation;
pub use isolation::LiveEventState;
mod observer;
pub use observer::SessionObserver;

const CONTROL_DELIVERY_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Copy)]
enum DeliveryMode {
    BestEffort,
    Required,
}

enum PublisherCommand {
    Event {
        envelope: Box<AdvisoryEnvelope>,
        delivery: DeliveryMode,
    },
    Flush(tokio::sync::oneshot::Sender<std::result::Result<(), String>>),
}

/// Advisory subject pattern for a session's live events.
///
/// Format: `sessions.{session_id}.events`
pub fn events_subject(session_id: &str) -> String {
    format!("sessions.{session_id}.events")
}

/// Envelope for advisory events published to the fan-out subject.
///
/// Each advisory message carries `after_seq` = the session-log stream's current
/// `last_seq` at emit time. Clients use this for dedup/ordering:
/// - Durable entries are applied by stream seq (monotonic, idempotent)
/// - Live origin must clear the client's sequence fence (`LiveEventState`),
///   which drops anything predating a `Cancel` the client has observed.
/// - An advisory envelope also requires `after_seq >= client's last-applied durable seq`
///
/// This ensures:
/// - No gap: durable replay complete to last_seq, then continue with live events
/// - No dup: seq idempotent, advisory filtered by after_seq
/// - On failover, advisory deltas may drop mid-turn; final state reconciles from durable log
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdvisoryEnvelope {
    /// The session-log stream sequence this advisory follows.
    /// Clients should only render this event if they have applied all durable
    /// entries up to and including this sequence.
    pub after_seq: u64,
    /// The actual agent event (Model chunk, tool progress, status, etc.)
    pub event: AgentEvent,
}

impl AdvisoryEnvelope {
    /// Create a new advisory envelope.
    pub fn new(after_seq: u64, event: AgentEvent) -> Self {
        Self { after_seq, event }
    }

    /// Serialize to JSON bytes for NATS publish.
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec(self)?)
    }

    /// Deserialize from JSON bytes.
    pub fn from_bytes(data: &[u8]) -> Result<Self> {
        Ok(serde_json::from_slice(data)?)
    }
}

/// NATS event sink that publishes AgentEvents to the advisory fan-out subject.
///
/// Implements `AgentEventSink` and wraps the worker's shared NATS client.
/// Each event is wrapped in an `AdvisoryEnvelope` with the current session-log
/// stream `last_seq` as `after_seq` for client-side dedup.
#[derive(Clone)]
pub struct NatsEventSink {
    /// NATS client for publishing (core NATS, non-durable).
    client: async_nats::Client,
    /// Cached fan-out subject (`sessions.{id}.events`).
    subject: String,
    /// Cached durable-log sequence this sink stamps on advisories as
    /// `after_seq`. Maintained WITHOUT a per-event JetStream round-trip:
    /// seeded at construction and advanced through the shared handle
    /// [`NatsEventSink::after_seq_handle`] hands the log backend, which
    /// raises it as durable entries are appended.
    /// Stale-low values are safe (a caught-up client just drops that advisory;
    /// advisory delivery is lossy by contract).
    after_seq: Arc<AtomicU64>,
    /// Ordered hand-off to the single publisher task. `emit` stamps and enqueues
    /// synchronously; one task drains this FIFO so advisories reach NATS in
    /// emission order. Previously `emit` spawned a task per event, which let
    /// concurrent publishes finish in any order — a warning and the notice that
    /// followed it could arrive swapped, and no consumer could recover the
    /// intended sequence.
    publisher: tokio::sync::mpsc::UnboundedSender<PublisherCommand>,
}

impl NatsEventSink {
    /// Create a new NATS event sink, seeding `after_seq` from the session
    /// log stream's current `last_sequence` (a single query, NOT per-event).
    ///
    /// # Arguments
    /// * `client` - Shared NATS client for core publish (non-durable)
    /// * `jetstream` - JetStream context, used ONCE to seed the seq
    /// * `session_id` - Session ID for subject routing
    pub async fn new(
        client: async_nats::Client,
        jetstream: jetstream::Context,
        session_id: impl Into<String>,
    ) -> Self {
        Self::create(client, jetstream, session_id, false).await
    }

    /// Like [`NatsEventSink::new`], but re-reads the session log stream's
    /// latest sequence immediately before each publish and re-stamps the
    /// envelope's `after_seq`.
    ///
    /// Use this for publishers that are NOT the session's own writer and keep
    /// publishing while that writer appends durable entries — the async
    /// dispatch progress watcher. A normally-constructed sink's cell is
    /// advanced by the log backend through [`NatsEventSink::after_seq_handle`],
    /// which an out-of-band publisher has no access to; without re-stamping,
    /// every client that applied newer durable entries would fence the
    /// advisories away. The session's own sinks do not need this: one JetStream
    /// stream-info request per published advisory is the price, and only the
    /// out-of-band publisher pays it.
    pub async fn with_live_seq_tracking(
        client: async_nats::Client,
        jetstream: jetstream::Context,
        session_id: impl Into<String>,
    ) -> Self {
        Self::create(client, jetstream, session_id, true).await
    }

    async fn create(
        client: async_nats::Client,
        jetstream: jetstream::Context,
        session_id: impl Into<String>,
        track_live_seq: bool,
    ) -> Self {
        let session_id = session_id.into();
        let stream_name = crate::nats_session_log::stream_name_for_session(&session_id);
        // One lookup for both the seed and the live-tracking handle; on
        // failure tracking stays unbound and the next publish retries it.
        let mut seed = 0;
        let mut live_stream = None;
        if let Ok(mut stream) = jetstream.get_stream(&stream_name).await {
            seed = stream
                .info()
                .await
                .map(|i| i.state.last_sequence)
                .unwrap_or(0);
            if track_live_seq {
                live_stream = Some(stream);
            }
        }
        let subject = events_subject(&session_id);
        let after_seq = Arc::new(AtomicU64::new(seed));
        let live_seq = if track_live_seq {
            Some(LiveSeq {
                jetstream,
                stream_name,
                stream: live_stream,
                after_seq: Arc::clone(&after_seq),
                rebind_not_before: None,
            })
        } else {
            None
        };
        let publisher = spawn_publisher(client.clone(), subject.clone(), live_seq);
        Self {
            client,
            subject,
            after_seq,
            publisher,
        }
    }

    fn envelope(&self, event: AgentEvent) -> AdvisoryEnvelope {
        AdvisoryEnvelope::new(self.after_seq.load(Ordering::Relaxed), event)
    }

    /// Handle to the shared `after_seq` cell, so the worker's append path can
    /// advance it as durable entries land.
    pub fn after_seq_handle(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.after_seq)
    }

    /// Publish an event to the advisory fan-out subject. Best-effort core NATS
    /// (non-durable); failures are logged, never propagated. `after_seq` comes
    /// from the cached atomic; generation authority is checked before publish.
    pub async fn publish_event(&self, event: AgentEvent) {
        let envelope = self.envelope(event);
        if let Err(error) = publish_live_envelope(&self.client, &self.subject, envelope, None).await
        {
            log::debug!("advisory event publish failed (lossy-OK): {error:#}");
        }
    }

    /// Wait until every event enqueued before this call has been published and
    /// flushed to the NATS server. Unlike ordinary advisory delivery, this is
    /// fallible because control events such as a committed handoff must not be
    /// overtaken or silently lost before the source turn finishes.
    pub async fn flush(&self) -> Result<()> {
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        self.publisher
            .send(PublisherCommand::Flush(reply_tx))
            .map_err(|_| anyhow::anyhow!("NATS event publisher stopped before flush"))?;
        await_flush_reply(reply_rx, CONTROL_DELIVERY_TIMEOUT).await
    }

    /// Enqueue a control event whose publish failure must be reported by the
    /// next [`Self::flush`]. Earlier best-effort advisory failures remain
    /// lossy and do not contaminate the control-event barrier.
    pub fn emit_required(&self, event: AgentEvent) {
        self.enqueue(event, DeliveryMode::Required);
    }

    fn enqueue(&self, event: AgentEvent, delivery: DeliveryMode) {
        let envelope = self.envelope(event);
        let _ = self.publisher.send(PublisherCommand::Event {
            envelope: Box::new(envelope),
            delivery,
        });
    }

    /// Publish a session-updated wake-up advisory carrying the current `after_seq`.
    ///
    /// This is used after appending durable control entries (HandoffCommitted,
    /// TurnEnd, HitlApprovalRequested, HitlApprovalDecision) to wake attached
    /// clients that are blocked waiting for advisory events on the `/events` SSE
    /// endpoint. The published event is a `SessionEvent::Generic` with text
    /// "session-updated", which the `/events` handler recognizes and converts to
    /// a `session-updated` SSE event.
    ///
    /// Best-effort delivery is acceptable — the 250ms debounce on the client
    /// provides batching, and clients can call `refresh_history()` to poll if
    /// no advisory arrives. This is a wake-up, not the authoritative signal.
    pub fn publish_session_updated(&self) {
        let after_seq = self.after_seq.load(Ordering::Relaxed);
        let event = AgentEvent::Session(harnx_core::event::SessionEvent::Generic {
            text: format!("session-updated:{}", after_seq),
        });
        // Best-effort: wake-up advisory doesn't need Required delivery semantics
        self.enqueue(event, DeliveryMode::BestEffort);
    }
}

/// Live per-publish re-stamp source for `after_seq`; see
/// [`NatsEventSink::with_live_seq_tracking`]. The stream handle binds
/// lazily: a construction-time lookup failure keeps `stream: None`, and the
/// next publish retries the lookup, so a transient outage cannot disable
/// tracking for the sink's whole lifetime.
#[derive(Clone)]
struct LiveSeq {
    jetstream: jetstream::Context,
    stream_name: String,
    stream: Option<jetstream::stream::Stream>,
    after_seq: Arc<AtomicU64>,
    /// Earliest retry of an unbound `get_stream`. Publishing is a single
    /// FIFO task, so a broker outage must not add one failed lookup per
    /// advisory; until this instant the publish keeps the stamped sequence.
    rebind_not_before: Option<tokio::time::Instant>,
}

/// How long an unbound live-seq source waits before retrying `get_stream`.
const LIVE_SEQ_REBIND_BACKOFF: Duration = Duration::from_secs(5);

impl LiveSeq {
    /// Refresh `after_seq` from the stream's current `last_sequence`, binding
    /// the stream handle first when a construction-time lookup failed. A
    /// binding or refresh failure keeps the stamped sequence — advisories are
    /// lossy by contract — and retries on the next publish.
    async fn restamp(&mut self, envelope: &mut AdvisoryEnvelope) {
        if self.stream.is_none() {
            if self
                .rebind_not_before
                .is_some_and(|not_before| tokio::time::Instant::now() < not_before)
            {
                return;
            }
            match self.rebind().await {
                Ok(()) => self.rebind_not_before = None,
                Err(error) => {
                    self.rebind_not_before =
                        Some(tokio::time::Instant::now() + LIVE_SEQ_REBIND_BACKOFF);
                    log::debug!(
                        "live after_seq tracking unavailable for '{}': {error}; \
                         advisories keep their previous stamp",
                        self.stream_name
                    );
                    return;
                }
            }
        }
        match self
            .stream
            .as_mut()
            .expect("rebind leaves a stream on success")
            .info()
            .await
        {
            Ok(info) => {
                let seq = info.state.last_sequence;
                self.after_seq.fetch_max(seq, Ordering::Relaxed);
                envelope.after_seq = self.after_seq.load(Ordering::Relaxed);
            }
            Err(error) => {
                log::debug!(
                    "live after_seq refresh failed for '{}': {error:#}",
                    self.stream_name
                );
            }
        }
    }

    async fn rebind(&mut self) -> anyhow::Result<()> {
        self.stream = Some(self.jetstream.get_stream(&self.stream_name).await?);
        Ok(())
    }
}

fn spawn_publisher(
    client: async_nats::Client,
    subject: String,
    mut live_seq: Option<LiveSeq>,
) -> tokio::sync::mpsc::UnboundedSender<PublisherCommand> {
    let (publisher, mut rx) = tokio::sync::mpsc::unbounded_channel::<PublisherCommand>();
    // Ends when every clone of this sink is dropped and the channel closes.
    tokio::spawn(async move {
        let mut pending_error = None;
        while let Some(command) = rx.recv().await {
            match command {
                PublisherCommand::Event { envelope, delivery } => {
                    let result = tokio::time::timeout(
                        CONTROL_DELIVERY_TIMEOUT,
                        publish_live_envelope(&client, &subject, *envelope, live_seq.as_mut()),
                    )
                    .await;
                    let error = match result {
                        Ok(Ok(())) => None,
                        Ok(Err(error)) => Some(format!("{error:#}")),
                        Err(_) => Some("publish advisory event timed out".to_string()),
                    };
                    if let Some(error) = error {
                        log::debug!("advisory event publish failed: {error}");
                        remember_publish_error(&mut pending_error, delivery, error);
                    }
                }
                PublisherCommand::Flush(reply) => {
                    let flush_error = match tokio::time::timeout(
                        CONTROL_DELIVERY_TIMEOUT,
                        client.flush(),
                    )
                    .await
                    {
                        Ok(Ok(())) => None,
                        Ok(Err(error)) => Some(format!("flush advisory events: {error}")),
                        Err(_) => Some("flush advisory events timed out".to_string()),
                    };
                    let result = pending_error.take().or(flush_error).map_or(Ok(()), Err);
                    let _ = reply.send(result);
                }
            }
        }
    });
    publisher
}

/// Interruption is a durable `Cancel` in the session log, and clients drop
/// what it superseded by sequence (`LiveEventState`), so the publisher has no
/// authority left to consult before sending.
///
/// With a live seq source, the envelope's `after_seq` is re-stamped from the
/// stream's current `last_sequence` right before the publish, so caught-up
/// clients do not fence the advisory away (J-A2). A failed refresh keeps the
/// stamped sequence: advisories are lossy by contract, and blocking the single
/// publisher FIFO on a control read would stall every later event.
async fn publish_live_envelope(
    client: &async_nats::Client,
    subject: &str,
    mut envelope: AdvisoryEnvelope,
    live_seq: Option<&mut LiveSeq>,
) -> Result<()> {
    if let Some(live) = live_seq {
        live.restamp(&mut envelope).await;
    }
    publish_envelope(client, subject, envelope).await
}

fn remember_publish_error(
    pending_error: &mut Option<String>,
    delivery: DeliveryMode,
    error: String,
) {
    if matches!(delivery, DeliveryMode::Required) {
        pending_error.get_or_insert(error);
    }
}

async fn await_flush_reply(
    reply_rx: tokio::sync::oneshot::Receiver<std::result::Result<(), String>>,
    wait: Duration,
) -> Result<()> {
    tokio::time::timeout(wait, reply_rx)
        .await
        .map_err(|_| anyhow::anyhow!("timed out waiting for NATS event flush"))?
        .map_err(|_| anyhow::anyhow!("NATS event publisher dropped flush acknowledgement"))?
        .map_err(anyhow::Error::msg)
}

#[cfg(test)]
mod delivery_tests {
    use super::*;

    #[test]
    fn only_required_publish_errors_reach_the_flush_barrier() {
        let mut pending_error = None;
        remember_publish_error(
            &mut pending_error,
            DeliveryMode::BestEffort,
            "lossy chunk failed".into(),
        );
        assert_eq!(pending_error, None);

        remember_publish_error(
            &mut pending_error,
            DeliveryMode::Required,
            "handoff commit failed".into(),
        );
        assert_eq!(pending_error.as_deref(), Some("handoff commit failed"));
    }

    #[tokio::test]
    async fn flush_ack_wait_is_bounded() {
        let (_reply_tx, reply_rx) = tokio::sync::oneshot::channel();

        let error = await_flush_reply(reply_rx, Duration::ZERO)
            .await
            .expect_err("a stalled publisher must time out");

        assert!(error.to_string().contains("timed out"));
    }
}

/// Publish one advisory. Best-effort core NATS (non-durable); failures are
/// logged, never propagated.
async fn publish_envelope(
    client: &async_nats::Client,
    subject: &str,
    envelope: AdvisoryEnvelope,
) -> Result<()> {
    let payload = envelope.to_bytes()?;
    client
        .publish(subject.to_string(), payload.into())
        .await
        .map_err(|error| anyhow::anyhow!("publish advisory event: {error}"))
}

impl AgentEventSink for NatsEventSink {
    fn emit(&self, event: AgentEvent) {
        // Stamp `after_seq` and enqueue synchronously, so both the ordering hint
        // and the queue position reflect the order events were emitted in. The
        // publisher task then sends them one at a time.
        //
        // This used to spawn a task per event, which never blocked the agent loop
        // but also gave up ordering: N detached publishes race, so a notice could
        // overtake the one emitted before it. Enqueuing is just as non-blocking
        // and needs no runtime handle. Delivery stays lossy by contract — a send
        // failure means the publisher task is gone, and is dropped as before.
        self.enqueue(event, DeliveryMode::BestEffort);
    }
}

// ---------------------------------------------------------------------------
// Client-side attach helper
// ---------------------------------------------------------------------------

/// Type alias for JetStream context to avoid needing async_nats in downstream crates.
pub type JetstreamContext = async_nats::jetstream::Context;

/// There is no external authority left to refresh: the sequence fence is
/// local state, advanced by [`LiveEventState::accept_interrupt`] as the
/// client observes a `Cancel` in durable history. Kept as an async no-op so
/// its many call sites (attach, history refresh, live receive) do not need
/// to change shape.
async fn refresh_live_authority(
    _js: &jetstream::Context,
    _session: &str,
    _live: &LiveEventState,
) -> Result<()> {
    Ok(())
}

/// Client-side helper for attaching to a session's event stream.
///
/// Provides gap-free, dup-free event delivery:
/// 1. Subscribes to `sessions.{id}.events`
/// 2. Loads durable history
/// 3. Applies durable entries by seq; live events require after_seq to clear
///    the client's sequence fence (last-applied durable seq, and any `Cancel`
///    observed since)
/// 4. Advisory ordering additionally requires after_seq >= last-applied
///
/// # Example
///
/// ```ignore
/// use harnx_runtime::nats_event_sink::SessionEventStream;
///
/// async fn attach_and_consume(jetstream: jetstream::Context, client: async_nats::Client, session_id: &str) {
///     let stream = SessionEventStream::attach(jetstream, client, session_id).await.unwrap();
///     
///     // First, process durable history
///     for (seq, entry) in stream.history() {
///         // Apply entry to local state
///     }
///     
///     // Then, consume live events
///     while let Some(envelope) = stream.next().await {
///         if stream.should_render(&envelope) {
///             // Render the advisory event
///         }
///     }
/// }
/// ```
pub struct SessionEventStream {
    /// Durable session log retained so a long-lived attachment can reconcile
    /// authoritative entries that do not have a matching advisory event.
    log: crate::nats_session_log::NatsSessionLog,
    /// History replayed from durable log (seq, entry pairs).
    history: Vec<(u64, harnx_core::session::SessionLogEntry)>,
    /// Last sequence number from durable history (for dedup).
    last_durable_seq: u64,
    /// Subscription to the advisory events subject.
    subscriber: async_nats::Subscriber,
    live: LiveEventState,
    jetstream: jetstream::Context,
    session_id: String,
    pending: Option<AdvisoryEnvelope>,
}

impl SessionEventStream {
    /// Attach to a session's event stream.
    ///
    /// 1. Subscribes to the advisory events subject
    /// 2. Loads generation fence state, then durable history
    /// 3. Returns history and the generation-filtered live stream
    ///
    /// # Arguments
    /// * `jetstream` - JetStream context for durable log access
    /// * `client` - NATS client for advisory subscription
    /// * `session_id` - Session to attach to
    pub async fn attach(
        jetstream: jetstream::Context,
        client: async_nats::Client,
        session_id: &str,
    ) -> Result<Self> {
        Self::attach_with_state(jetstream, client, session_id, LiveEventState::default()).await
    }

    pub async fn attach_with_state(
        jetstream: jetstream::Context,
        client: async_nats::Client,
        session_id: &str,
        live: LiveEventState,
    ) -> Result<Self> {
        // 1. Subscribe to advisory events FIRST, then load durable history.
        //    Ordering matters: any advisory emitted while we replay the log
        //    would be lost if we subscribed afterwards. Subscribing first means
        //    such advisories are buffered by the subscription; the `after_seq`
        //    dedup rule then drops the ones already covered by the history we
        //    load next, and renders the genuinely-newer ones — no gap, no dup.
        let subject = events_subject(session_id);
        let subscriber = client
            .subscribe(subject)
            .await
            .map_err(|e| anyhow::anyhow!("failed to subscribe to events subject: {e}"))?;

        Self::finish_attach(jetstream, session_id, live, subscriber).await
    }

    async fn finish_attach(
        jetstream: jetstream::Context,
        session_id: &str,
        live: LiveEventState,
        subscriber: async_nats::Subscriber,
    ) -> Result<Self> {
        // Unknown authority disables live effects, but does not hide committed history.
        if let Err(error) = refresh_live_authority(&jetstream, session_id, &live).await {
            log::debug!("live generation unavailable at attachment: {error:#}");
        }

        // 2. Load durable history (after subscribing).
        let log = crate::nats_session_log::NatsSessionLog::new(jetstream.clone(), session_id);
        let history = log.load_events_async().await?;
        let last_durable_seq = history.last().map(|(seq, _)| *seq).unwrap_or(0);

        Ok(Self {
            log,
            history,
            last_durable_seq,
            subscriber,
            live,
            jetstream,
            session_id: session_id.into(),
            pending: None,
        })
    }

    pub fn live_state(&self) -> &LiveEventState {
        &self.live
    }

    pub async fn refresh_generation(&self) -> Result<()> {
        refresh_live_authority(&self.jetstream, &self.session_id, &self.live).await
    }

    /// Replace an admission-time observer before following; never stamp events here.
    pub async fn use_live_state(&mut self, live: LiveEventState) -> Result<()> {
        self.live = live;
        self.refresh_generation().await
    }

    /// Get the durable history (replayed entries).
    pub fn history(&self) -> &[(u64, harnx_core::session::SessionLogEntry)] {
        &self.history
    }

    /// Get the last applied durable sequence number.
    pub fn last_applied_seq(&self) -> u64 {
        self.last_durable_seq
    }

    /// Append durable entries written since this stream attached.
    ///
    /// Advisory delivery is intentionally lossy, and some authoritative
    /// entries such as `TurnEnd` do not emit a corresponding advisory. Clients
    /// that infer state from the durable history can call this after a quiet
    /// interval to converge without reconnecting the subscription.
    pub async fn refresh_history(&mut self) -> Result<bool> {
        if let Err(error) = self.refresh_generation().await {
            log::debug!("live generation unavailable during history refresh: {error:#}");
        }
        let entries = self
            .log
            .load_events_after_async(self.last_durable_seq)
            .await?;
        let Some((last_seq, _)) = entries.last() else {
            return Ok(false);
        };
        self.last_durable_seq = *last_seq;
        self.history.extend(entries);
        Ok(true)
    }

    /// Receive the next advisory envelope.
    ///
    /// Returns `None` when the subscription is closed.
    ///
    /// Client dedup rule: render the advisory only if `should_render` is true
    /// (generation identity, local stop and durable sequence checks).
    pub async fn next(&mut self) -> Option<AdvisoryEnvelope> {
        use futures_util::StreamExt;

        loop {
            if self.pending.is_none() {
                let msg = self.subscriber.next().await?;
                match AdvisoryEnvelope::from_bytes(&msg.payload) {
                    Ok(envelope) => self.pending = Some(envelope),
                    Err(error) => {
                        log::warn!("skipping malformed NATS advisory payload: {error:#}");
                        continue;
                    }
                }
            }
            // Retain the envelope on self while awaiting authority: select!
            // cancellation must not lose it before the final drain can inspect it.
            if let Err(error) = self.refresh_generation().await {
                log::warn!("cannot resolve live event generation: {error:#}");
                self.pending = None;
                continue;
            }
            return self.pending.take();
        }
    }

    /// Drain already-buffered events only after `refresh_generation` has completed.
    /// Unlike polling `next`, this cannot consume a message then abandon its fence read.
    pub fn try_next(&mut self) -> Option<AdvisoryEnvelope> {
        try_buffered_advisory(&mut self.pending, &mut self.subscriber)
    }

    /// Check if an advisory envelope should be rendered.
    ///
    /// Generation mismatch or local stop always rejects, regardless of sequence.
    /// Dedup rule: render only if the advisory's `after_seq` is `>=` the last
    /// durable seq the client has applied. `>=` (not `>`) is required so a
    /// freshly-attached client (history replayed to seq N) still renders the
    /// LIVE advisories of the in-flight turn — those carry `after_seq = N`
    /// because they *follow* durable entry N (the next durable entry,
    /// e.g. the final AssistantMessage, is not yet written). A stale advisory
    /// from before the client's position (`after_seq < last_durable_seq`) is
    /// dropped. The authoritative final state always comes from the durable
    /// log; advisories are lossy previews.
    pub fn should_render(&self, envelope: &AdvisoryEnvelope) -> bool {
        self.live.should_render(envelope, self.last_durable_seq)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use harnx_core::event::{ModelEvent, NoticeEvent};

    #[test]
    fn advisory_envelope_serializes() {
        let event = AgentEvent::Notice(NoticeEvent::Info("hello".into()));
        let envelope = AdvisoryEnvelope::new(42, event);
        let bytes = envelope.to_bytes().unwrap();
        assert!(!bytes.is_empty());

        let back = AdvisoryEnvelope::from_bytes(&bytes).unwrap();
        assert_eq!(back.after_seq, 42);
    }

    #[test]
    fn advisory_envelope_wraps_model_chunk() {
        let event = AgentEvent::Model(ModelEvent::MessageChunk {
            blocks: vec![harnx_core::event::ContentBlock::Text("Hello world".into())],
        });
        let envelope = AdvisoryEnvelope::new(100, event);
        let bytes = envelope.to_bytes().unwrap();
        let back = AdvisoryEnvelope::from_bytes(&bytes).unwrap();
        assert_eq!(back.after_seq, 100);
    }

    #[test]
    fn should_render_dedup_rule() {
        // Mirrors SessionEventStream::should_render. last_durable_seq = 10:
        // - after_seq = 15 -> render (newer advisory)
        // - after_seq = 10 -> RENDER: live advisories of the in-flight turn
        //   carry the durable seq they FOLLOW (10); a client caught up to 10
        //   must still see them as live preview.
        // - after_seq = 5  -> DROP (stale, predates client position)
        fn render(after_seq: u64, last_durable_seq: u64) -> bool {
            let live = LiveEventState::default();
            let envelope = AdvisoryEnvelope::new(
                after_seq,
                AgentEvent::Notice(NoticeEvent::Info("test".into())),
            );
            live.should_render(&envelope, last_durable_seq)
        }
        assert!(render(15, 10), "newer advisory must render");
        assert!(
            render(10, 10),
            "live advisory following the client's last durable seq must render"
        );
        assert!(!render(5, 10), "stale advisory must not render");

        // Sanity: envelopes carry the after_seq through serde.
        let event = AgentEvent::Notice(NoticeEvent::Info("test".into()));
        let env = AdvisoryEnvelope::new(15, event);
        let back = AdvisoryEnvelope::from_bytes(&env.to_bytes().unwrap()).unwrap();
        assert_eq!(back.after_seq, 15);
    }
}

#[cfg(test)]
#[path = "nats_event_sink/isolation_tests.rs"]
mod isolation_tests;

fn try_buffered_advisory(
    pending: &mut Option<AdvisoryEnvelope>,
    subscriber: &mut async_nats::Subscriber,
) -> Option<AdvisoryEnvelope> {
    use futures_util::{FutureExt, StreamExt};
    if pending.is_some() {
        return pending.take();
    }
    loop {
        let message = subscriber.next().now_or_never()??;
        if let Ok(envelope) = AdvisoryEnvelope::from_bytes(&message.payload) {
            return Some(envelope);
        }
    }
}
