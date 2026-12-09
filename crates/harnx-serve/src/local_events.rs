//! One count-bounded actor broadcast; compactions occupy their producer position
//! as lightweight tickets, never as snapshots or an unbounded relay backlog.

use crate::{local_observer::LocalObserver, session_actor_types::SessionKey};
use ag_ui_core::event::Event;
use harnx_core::event::SessionEvent;
use std::sync::Arc;
use tokio::sync::broadcast;

#[derive(Clone)]
pub(crate) enum LocalEvent {
    Event(Event),
    Advisory {
        event: Event,
        stamp: AdvisoryStamp,
    },
    Compaction {
        key: SessionKey,
        config: harnx_runtime::config::GlobalConfig,
        through_seq: Option<u64>,
        completed: SessionEvent,
    },
    Attachments(Arc<LocalObserver>),
    Interaction(Arc<LocalObserver>),
}

impl std::fmt::Debug for LocalEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Event(_) => "LocalEvent::Event",
            Self::Advisory { .. } => "LocalEvent::Advisory",
            Self::Compaction { .. } => "LocalEvent::Compaction",
            Self::Attachments(_) => "LocalEvent::Attachments",
            Self::Interaction(_) => "LocalEvent::Interaction",
        })
    }
}

impl LocalEvent {
    /// Materialized compatibility for standalone event adapters and test
    /// oracles. Migrated HTTP local/remote streams consume source tickets.
    pub async fn legacy_events(
        self,
        features: crate::transcript_snapshot::SnapshotFeatures,
    ) -> Vec<Event> {
        match self {
            Self::Event(event) | Self::Advisory { event, .. } => {
                features.expand_live_event(event).collect()
            }
            Self::Compaction {
                key,
                config,
                through_seq,
                completed,
            } => {
                let config = config.read().clone();
                let refreshed = async {
                    let read = LocalObserver::load(&config, &key, through_seq).await?;
                    let marker = read.source()?.compaction().await?;
                    let snapshot = read.materialize().await?;
                    Ok::<_, anyhow::Error>((marker, snapshot))
                }
                .await;
                match refreshed {
                    Ok((marker, snapshot)) => {
                        let mut events = vec![crate::ag_ui::compacting_completed_event(
                            completed,
                            marker.as_ref(),
                        )];
                        events.extend(snapshot.events_for(features));
                        events
                    }
                    Err(error) => {
                        log::warn!("Failed to refresh compacted transcript: {error:#}");
                        vec![crate::ag_ui::compacting_completed_event(completed, None)]
                    }
                }
            }
            Self::Attachments(read) => {
                match (read.materialize().await, read.materialize_entries().await) {
                    (Ok(snapshot), Ok(entries)) => {
                        crate::ag_ui::message_attachment_snapshot_events(
                            &snapshot.messages,
                            &entries,
                        )
                    }
                    _ => Vec::new(),
                }
            }
            Self::Interaction(read) => match read.pending_event().await {
                Ok(event) => event.into_iter().collect(),
                Err(error) => {
                    log::warn!("Failed to refresh pending interaction: {error:#}");
                    Vec::new()
                }
            },
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct AdvisoryStamp {
    pub after_seq: u64,
    pub live: harnx_runtime::nats_event_sink::LiveEventState,
}

#[derive(Clone)]
pub(crate) struct LocalEventSender {
    tx: broadcast::Sender<LocalEvent>,
    advisory: Option<Arc<parking_lot::Mutex<Option<AdvisoryStamp>>>>,
}

pub(crate) struct AdvisoryScope(Arc<parking_lot::Mutex<Option<AdvisoryStamp>>>);

impl Drop for AdvisoryScope {
    fn drop(&mut self) {
        *self.0.lock() = None;
    }
}

impl LocalEventSender {
    pub fn channel(capacity: usize) -> Self {
        Self {
            tx: broadcast::channel(capacity).0,
            advisory: None,
        }
    }
    /// Scope belongs to one synchronous event mapper, not the actor's sender.
    pub fn scoped(&self) -> Self {
        Self {
            tx: self.tx.clone(),
            advisory: Some(Default::default()),
        }
    }
    pub fn advisory_scope(&self, stamp: AdvisoryStamp) -> AdvisoryScope {
        let scope = self.advisory.as_ref().expect("scoped event sender");
        *scope.lock() = Some(stamp);
        AdvisoryScope(scope.clone())
    }
    pub fn send(
        &self,
        event: Event,
    ) -> Result<usize, Box<broadcast::error::SendError<LocalEvent>>> {
        self.record_payload(&event);
        let stamp = self
            .advisory
            .as_ref()
            .and_then(|scope| scope.lock().clone());
        self.tx
            .send(match stamp {
                Some(stamp) => LocalEvent::Advisory { event, stamp },
                None => LocalEvent::Event(event),
            })
            .map_err(Box::new)
    }
    pub fn output(&self, event: LocalEvent) {
        if log::log_enabled!(target: "harnx_observer_resources", log::Level::Debug) {
            match &event {
                LocalEvent::Event(event) | LocalEvent::Advisory { event, .. } => {
                    self.record_payload(event)
                }
                _ => {
                    log::debug!(target: "harnx_observer_resources", "observer_resource local_ticket_bytes={} local_retained_count={}", std::mem::size_of::<LocalEvent>(), self.tx.len())
                }
            }
        }
        let _ = self.tx.send(event);
    }

    // qual:allow(srp, slm) reason: "Private sender diagnostic is kept beside send paths; it never touches payloads unless explicitly enabled."
    fn record_payload(&self, event: &Event) {
        if log::log_enabled!(target: "harnx_observer_resources", log::Level::Debug) {
            if let Ok(bytes) = harnx_runtime::observer_replay::resources::serialized_bytes(event) {
                log::debug!(target: "harnx_observer_resources", "observer_resource local_event_payload_bytes={bytes} local_retained_count={}", self.tx.len());
            }
        }
    }
    pub fn subscribe(&self) -> LocalEventReceiver {
        LocalEventReceiver {
            inner: self.tx.subscribe(),
            #[cfg(test)]
            pending: Default::default(),
        }
    }
}

pub struct LocalEventReceiver {
    pub(crate) inner: broadcast::Receiver<LocalEvent>,
    #[cfg(test)]
    pending: std::collections::VecDeque<Event>,
}

#[cfg(test)]
impl LocalEventReceiver {
    pub async fn try_recv_async(&mut self) -> Result<Event, broadcast::error::TryRecvError> {
        loop {
            if let Some(event) = self.pending.pop_front() {
                return Ok(event);
            }
            let item = self.inner.try_recv()?;
            self.pending.extend(
                item.legacy_events(crate::transcript_snapshot::SnapshotFeatures::default())
                    .await,
            );
        }
    }

    // Materialized adapter only for legacy semantic unit assertions. Production
    // writers consume the ticket stream directly, never this test oracle.
    pub async fn recv(&mut self) -> Result<Event, broadcast::error::RecvError> {
        loop {
            if let Some(event) = self.pending.pop_front() {
                return Ok(event);
            }
            let item = self.inner.recv().await?;
            self.pending.extend(
                item.legacy_events(crate::transcript_snapshot::SnapshotFeatures::default())
                    .await,
            );
        }
    }
}

#[cfg(test)]
impl LocalEventReceiver {
    pub fn try_recv(&mut self) -> Result<Event, broadcast::error::TryRecvError> {
        if let Some(event) = self.pending.pop_front() {
            return Ok(event);
        }
        match self.inner.try_recv()? {
            LocalEvent::Event(event) | LocalEvent::Advisory { event, .. } => Ok(event),
            _ => panic!("source tickets require the async test adapter"),
        }
    }
}

#[cfg(test)]
mod tests;
