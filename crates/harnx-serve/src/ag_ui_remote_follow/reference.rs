//! Remote-follow stream for AG-UI clients observing a session whose turn
//! is being driven by a remote NATS worker.
//!
//! When a Web UI client opens a promptless `/run` against a session whose
//! local actor doesn't own the run, this module follows durable pending work
//! and the remote worker's advisory stream. Before the first lease it waits
//! within the configured acquisition budget instead of synthesizing RUN_FINISHED.

#[path = "frames.rs"]
mod frames;
#[path = "isolation.rs"]
mod isolation;
#[path = "pending.rs"]
mod pending;

#[cfg(test)]
#[path = "isolation_tests.rs"]
mod isolation_tests;
#[cfg(test)]
#[path = "pending_tests.rs"]
mod pending_tests;
#[cfg(test)]
pub(crate) use frames::event_frames;
pub(crate) use frames::{event_frames_with_guard, QueuedEvent};
use isolation::RemoteInterruptWatch;
#[cfg(test)]
pub(crate) use pending::terminal_from_history;
use std::time::Duration;

use ag_ui_core::event::Event;
use anyhow::Result;
use bytes::Bytes;
use harnx_core::{event::AgentEventSink, session::SessionLogEntry};
use harnx_runtime::{
    config::Config,
    nats_event_sink::{AdvisoryEnvelope, JetstreamContext, SessionEventStream},
    nats_lease::session_has_active_lease,
};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio_stream::StreamExt as _;

use crate::ag_ui::{GuardedEventStream, UsageContextSnapshot};

use crate::{
    ag_ui::{frame_event, AgUiSink},
    ag_ui_sync::{frame_run_boundary_event, frame_run_error_event},
    transcript_snapshot::SnapshotFeatures,
};

/// Poll interval for checking lease status and refreshing history.
/// First tick fires immediately, then every 1s.
/// With LEASE_ABSENT_THRESHOLD=5, the effective crash-detection margin
/// is ~4s after the first poll, which is well within the ~30s lease TTL
/// and provides a comfortable buffer before a worker's next renewal.
const LEASE_POLL_INTERVAL: Duration = Duration::from_secs(1);

/// Number of consecutive lease-absent polls before declaring worker crash.
/// At 1s poll interval, this yields ~4s effective latency (first tick
/// is immediate). Chosen to be well under the ~30s lease TTL, allowing
/// time for transient network issues to resolve before giving up.
pub(crate) const LEASE_ABSENT_THRESHOLD: usize = 5;

pub(crate) const WORKER_LOST_MESSAGE: &str =
    "The worker handling this session stopped without answering. Check the worker log for the underlying failure.";

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum RemoteFollowTerminal {
    Finished,
    Error(String),
}

pub(crate) fn remote_terminal_frame(
    terminal: RemoteFollowTerminal,
    thread_id: &str,
    run_id: &str,
) -> Bytes {
    match terminal {
        RemoteFollowTerminal::Finished => {
            Bytes::from(frame_run_boundary_event("RUN_FINISHED", thread_id, run_id))
        }
        RemoteFollowTerminal::Error(message) => {
            Bytes::from(frame_run_error_event(thread_id, run_id, &message))
        }
    }
}

// The worker may have finished since the actor's subscription snapshot.
fn complete_remote_attach(
    params: RemoteEventStreamParams<'_>,
    terminal: RemoteFollowTerminal,
    history: &[(u64, SessionLogEntry)],
    boundary: [Bytes; 2],
) -> Result<GuardedEventStream> {
    let hydration_frames =
        pending::completion_events(history, params.session_id, params.session_base.as_ref())?
            .into_iter()
            .flat_map(|event| params.features.expand_live_event(event))
            .filter_map(|event| frame_event(&event).ok().map(Bytes::from))
            .collect();
    Ok(completed_remote_stream(
        boundary,
        params
            .snapshot_frame
            .filter(|_| params.session_base.is_none()),
        hydration_frames,
        remote_terminal_frame(terminal, params.thread_id, params.run_id),
    ))
}

struct RemoteEventStreamParams<'a> {
    session_id: &'a str,
    run_id: &'a str,
    thread_id: &'a str,
    snapshot_frame: Option<Bytes>,
    session_base: Option<harnx_core::session::Session>,
    features: SnapshotFeatures,
}

pub(crate) fn completed_remote_stream(
    initial_frames: [Bytes; 2],
    snapshot_frame: Option<Bytes>,
    control_frames: Vec<Bytes>,
    terminal_frame: Bytes,
) -> GuardedEventStream {
    let frames: Vec<Bytes> = initial_frames
        .into_iter()
        .chain(snapshot_frame)
        .chain(control_frames)
        .chain(std::iter::once(terminal_frame))
        .collect();
    GuardedEventStream {
        stream: Box::pin(tokio_stream::iter(frames)),
        guard: std::sync::Arc::new(std::sync::Mutex::new(
            crate::ag_ui_lifecycle::LiveStreamGuard::default(),
        )),
    }
}

struct FollowTaskParams {
    interrupt_watch: RemoteInterruptWatch,
    event_stream: SessionEventStream,
    jetstream: JetstreamContext,
    session_id: String,
    tx: tokio::sync::mpsc::Sender<QueuedEvent>,
    through_seq: u64,
    claim_watchdog: Option<harnx_runtime::nats_session::SessionLeaseWatchdog>,
    session_base: Option<harnx_core::session::Session>,
}

async fn remote_follow_task(params: FollowTaskParams) -> Result<RemoteFollowTerminal> {
    let live = params.event_stream.live_state().clone();
    let interrupt_watch = params.interrupt_watch.clone();
    // Stop observation must stay pollable while history reads or a full output
    // queue hold the follower. Closing the channel settles the wire lifecycle.
    tokio::select! {
        biased;
        result = async move { interrupt_watch.wait_for_stop().await } => {
            // Fence first, then detach: anything still queued from below the
            // `Cancel` is output the interrupt already ended, and the fence
            // outlives this attachment where `retire` does not.
            if let Ok((cancel_seq, _)) = &result {
                live.accept_interrupt(*cancel_seq);
            }
            live.retire();
            result.map(|(_, timeout)| match timeout {
                Some(message) => RemoteFollowTerminal::Error(message),
                None => RemoteFollowTerminal::Finished,
            })
        }
        result = follow_remote_turn(params) => result,
    }
}

async fn follow_remote_turn(mut params: FollowTaskParams) -> Result<RemoteFollowTerminal> {
    let tx_for_close = params.tx.clone();
    let mut forwarder =
        AdvisoryForwarder::new(params.tx).with_session_base(params.session_base.clone());
    let mut poller = RemoteTurnPoller::new(
        params.jetstream,
        params.session_id.clone(),
        params.through_seq,
        params.claim_watchdog,
    );
    let mut lease_poll_interval = tokio::time::interval(LEASE_POLL_INTERVAL);
    lease_poll_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            envelope = params.event_stream.next() => {
                if !forwarder
                    .forward(&mut params.event_stream, envelope, &params.session_id)
                    .await?
                {
                    break Ok(RemoteFollowTerminal::Finished);
                }
            }
            _ = lease_poll_interval.tick() => {
                match poller.poll(&mut params.event_stream).await {
                    Ok(Some(terminal)) => {
                        let base = params.session_base.as_ref().filter(|_| {
                            terminal == RemoteFollowTerminal::Finished
                        });
                        pending::hydrate_completion(&tx_for_close, &params.event_stream,
                            &params.session_id, base).await?;
                        break Ok(terminal);
                    },
                    Ok(None) => {}
                    Err(err) => break Err(err),
                }
            }
            _ = tx_for_close.closed() => break Ok(RemoteFollowTerminal::Finished),
        }
    }
}

pub(crate) struct AdvisoryForwarder {
    sink: AgUiSink,
    event_rx: UnboundedReceiver<Event>,
    tx: tokio::sync::mpsc::Sender<QueuedEvent>,
    session_base: harnx_core::session::Session,
}

impl AdvisoryForwarder {
    pub(crate) fn new(tx: tokio::sync::mpsc::Sender<QueuedEvent>) -> Self {
        let (event_tx, event_rx) = tokio::sync::mpsc::unbounded_channel();
        let message_id = ag_ui_core::types::ids::MessageId::random();
        Self {
            sink: AgUiSink::new_for_remote_follow(event_tx, message_id),
            event_rx,
            tx,
            session_base: Default::default(),
        }
    }

    fn with_session_base(mut self, base: Option<harnx_core::session::Session>) -> Self {
        self.session_base = base.unwrap_or_default();
        self
    }

    async fn forward(
        &mut self,
        event_stream: &mut SessionEventStream,
        envelope: Option<AdvisoryEnvelope>,
        session_id: &str,
    ) -> Result<bool> {
        let Some(envelope) = envelope else {
            log::debug!("Remote advisory subscription closed for session {session_id}");
            return Ok(false);
        };
        if !event_stream.should_render(&envelope) {
            return Ok(true);
        }
        // Carry the advisory's sequence with the frames it maps to: the queue
        // re-checks it against the fence when they reach the wire, which may be
        // long after an interrupt has landed.
        let after_seq = envelope.after_seq;
        if matches!(
            envelope.event,
            harnx_core::event::AgentEvent::Session(
                harnx_core::event::SessionEvent::CompactingCompleted { .. }
            )
        ) {
            // Advisory receipt advances generation state, not durable history.
            if let Err(error) = event_stream.refresh_history().await {
                log::warn!(
                    "Failed to refresh compaction history for session {session_id}: {error:#}"
                );
            }
        }
        let history = event_stream.history();
        let end = history.partition_point(|(seq, _)| *seq <= after_seq);
        self.emit_with_history(envelope.event, &history[..end]);
        Ok(self.drain_events(after_seq).await)
    }

    fn emit_with_history(
        &self,
        event: harnx_core::event::AgentEvent,
        history: &[(u64, SessionLogEntry)],
    ) {
        let harnx_core::event::AgentEvent::Session(
            completed @ harnx_core::event::SessionEvent::CompactingCompleted { .. },
        ) = event
        else {
            self.sink.emit(event);
            return;
        };
        let snapshot = crate::transcript_snapshot::HistorySnapshot::from_entries(
            history,
            &self.session_base,
            true,
        )
        .map_err(|error| log::warn!("Failed to refresh compacted transcript: {error:#}"))
        .ok();
        self.sink.emit_compacting_completed(completed, snapshot);
    }

    async fn drain_events(&mut self, after_seq: u64) -> bool {
        while let Ok(event) = self.event_rx.try_recv() {
            let queued = QueuedEvent { after_seq, event };
            if self.tx.send(queued).await.is_err() {
                return false;
            }
        }
        true
    }

    /// Queue one agent event as if an advisory carrying `after_seq` had mapped
    /// to it, so a test can place output either side of an interrupt fence.
    #[cfg(test)]
    pub(crate) async fn forward_agent_event(
        &mut self,
        after_seq: u64,
        event: harnx_core::event::AgentEvent,
    ) -> bool {
        self.sink.emit(event);
        self.drain_events(after_seq).await
    }
}

struct RemoteTurnPoller {
    jetstream: JetstreamContext,
    session_id: String,
    through_seq: u64,
    lease_absent_count: usize,
    claim_watchdog: Option<harnx_runtime::nats_session::SessionLeaseWatchdog>,
    lease_config: harnx_runtime::nats_lease::NatsLeaseConfig,
    lease_bucket: Option<async_nats::jetstream::kv::Store>,
}

impl RemoteTurnPoller {
    fn new(
        jetstream: JetstreamContext,
        session_id: String,
        through_seq: u64,
        claim_watchdog: Option<harnx_runtime::nats_session::SessionLeaseWatchdog>,
    ) -> Self {
        Self {
            jetstream,
            session_id,
            through_seq,
            lease_absent_count: 0,
            claim_watchdog,
            lease_config: harnx_runtime::nats_lease::NatsLeaseConfig::default(),
            lease_bucket: None,
        }
    }

    async fn lease_active(&mut self) -> Result<bool> {
        if self.lease_bucket.is_none() {
            let bucket = harnx_metrics::time_nats_operation(
                "kv_bucket_open",
                self.jetstream.get_key_value(&self.lease_config.bucket),
            )
            .await;
            match bucket {
                Ok(bucket) => self.lease_bucket = Some(bucket),
                Err(error) if harnx_runtime::nats_admin::kv_bucket_missing(&error) => {
                    return Ok(false)
                }
                Err(error) => {
                    return Err(anyhow::anyhow!(
                        "Failed to open NATS lease bucket '{}': {error}",
                        self.lease_config.bucket
                    ))
                }
            }
        }
        // Retry opening a missing bucket on the next poll; retain a successful
        // handle so steady-state polls only read the lease key.
        let bucket = self.lease_bucket.as_ref().expect("lease bucket opened");
        match harnx_runtime::nats_lease::lease_holder_in(
            bucket,
            &self.lease_config,
            &self.session_id,
        )
        .await
        {
            Ok(holder) => Ok(holder.is_some()),
            Err(_) => {
                // The bucket may have been deleted/recreated since it was cached.
                self.lease_bucket = None;
                session_has_active_lease(&self.jetstream, &self.session_id).await
            }
        }
    }

    async fn poll(
        &mut self,
        event_stream: &mut SessionEventStream,
    ) -> Result<Option<RemoteFollowTerminal>> {
        let lease_active = self.lease_active().await?;
        let _history_updated = event_stream.refresh_history().await?;
        if let Some(terminal) =
            pending::terminal_from_history(event_stream.history(), self.through_seq)
        {
            return Ok(Some(terminal));
        }
        if lease_active {
            self.claim_watchdog = None;
        } else if let Some(watchdog) = &mut self.claim_watchdog {
            return Ok(watchdog
                .check(&self.jetstream, &self.session_id)
                .await
                .map(RemoteFollowTerminal::Error));
        }
        let terminal = terminal_after_lease_poll(&mut self.lease_absent_count, lease_active);
        if terminal.is_some() {
            log::warn!(
                "Lease absent for {} consecutive polls with no TurnEnd for session {}, reporting worker loss",
                self.lease_absent_count,
                self.session_id
            );
        }
        Ok(terminal)
    }
}

pub(crate) fn terminal_after_lease_poll(
    lease_absent_count: &mut usize,
    lease_active: bool,
) -> Option<RemoteFollowTerminal> {
    if lease_active {
        *lease_absent_count = 0;
        return None;
    }

    *lease_absent_count += 1;
    (*lease_absent_count >= LEASE_ABSENT_THRESHOLD)
        .then(|| RemoteFollowTerminal::Error(WORKER_LOST_MESSAGE.to_string()))
}

#[cfg(test)]
#[path = "compaction_tests.rs"]
mod compaction_tests;
#[cfg(test)]
#[path = "reasoning_tests.rs"]
mod reasoning_tests;
