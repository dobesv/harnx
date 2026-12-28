//! Wake-up/advisory attachment without materializing a transcript.

use super::{events_subject, AdvisoryEnvelope, LiveEventState};
use crate::nats_session_log::{DurableObserver, NatsSessionLog, ObserverCut};
use crate::nats_session_metadata::{SessionMetadata, SessionMetadataStore};
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use futures_util::StreamExt;

/// Advisory subscription plus a fixed initial cut. Attaching to a cohort
/// session reads its newest entry once, to bound the cut; identity checks
/// after that read no entries.
///
/// async-nats's existing count-bounded subscription remains unchanged. This is
/// not a byte-bounded broker queue or a promise of lossless transient delivery.
pub struct SessionObserver {
    reader: DurableObserver,
    cut: ObserverCut,
    subscriber: async_nats::Subscriber,
    live: LiveEventState,
    pending: Option<AdvisoryEnvelope>,
}

/// Subscribe to the session's advisories. Do it before capturing the session's
/// cut or opening its log.
pub(crate) async fn subscribe(
    jetstream: &async_nats::jetstream::Context,
    storage_key: &str,
) -> Result<async_nats::Subscriber> {
    // Use the log reader's connection: its later round trip to JetStream
    // must follow SUB on the broker, even if callers own other clients.
    // flush alone writes bytes; it is not a server acknowledgment.
    let client = jetstream.client();
    // Flush can wait indefinitely while this client reconnects. Keep the
    // subscriber inside the bounded setup future so failure drops it too.
    tokio::time::timeout(harnx_nats_common::recovery::RECOVERY_TIMEOUT, async {
        let subscriber = client
            .subscribe(events_subject(storage_key))
            .await
            .context("Subscribe observer to session events")?;
        client
            .flush()
            .await
            .context("Flush observer subscription")?;
        Ok::<_, anyhow::Error>(subscriber)
    })
    .await
    .context("Timed out setting up observer subscription")?
}

impl SessionObserver {
    pub async fn attach(
        jetstream: async_nats::jetstream::Context,
        storage_key: &str,
        store: SessionMetadataStore,
        metadata_created_at: DateTime<Utc>,
    ) -> Result<Self> {
        let subscriber = subscribe(&jetstream, storage_key).await?;
        let mut reader = DurableObserver::new(
            NatsSessionLog::new(jetstream, storage_key),
            store,
            metadata_created_at,
        );
        let cut = reader.capture_cut().await?;
        Ok(Self::new(reader, cut, subscriber))
    }

    /// [`Self::attach`] to the incarnation `metadata` names, a record the
    /// caller has just read: the cut's capture starts from it instead of
    /// reading it again.
    pub async fn attach_to_record(
        jetstream: async_nats::jetstream::Context,
        storage_key: &str,
        store: SessionMetadataStore,
        metadata: &SessionMetadata,
    ) -> Result<Self> {
        let subscriber = subscribe(&jetstream, storage_key).await?;
        let mut reader = DurableObserver::new(
            NatsSessionLog::new(jetstream, storage_key),
            store,
            metadata.created_at,
        );
        let cut = reader.capture_cut_through_with(metadata, u64::MAX).await?;
        Ok(Self::new(reader, cut, subscriber))
    }

    fn new(reader: DurableObserver, cut: ObserverCut, subscriber: async_nats::Subscriber) -> Self {
        Self {
            reader,
            cut,
            subscriber,
            live: LiveEventState::default(),
            pending: None,
        }
    }

    pub(crate) fn durable_reader(&self) -> DurableObserver {
        self.reader.clone()
    }

    /// Advisory-only intake for an execution follower that validates identity
    /// and polls durable state on its own cadence, not once per token.
    pub async fn next_advisory(&mut self) -> Result<Option<AdvisoryEnvelope>> {
        loop {
            let Some(message) = self.subscriber.next().await else {
                return Ok(None);
            };
            match AdvisoryEnvelope::from_bytes(&message.payload) {
                Ok(envelope) => return Ok(Some(envelope)),
                Err(error) => log::warn!("skipping malformed NATS advisory payload: {error:#}"),
            }
        }
    }

    /// Nonblocking final drain after validating the pinned durable reader.
    pub(crate) fn try_next_advisory(&mut self) -> Option<AdvisoryEnvelope> {
        super::try_buffered_advisory(&mut self.pending, &mut self.subscriber)
    }

    pub fn cut(&self) -> &ObserverCut {
        &self.cut
    }

    /// Capture later work without changing the initial cut or delivery fence.
    /// Callers own discovery cursors separately from ordered output authority.
    pub async fn capture_cut(&mut self) -> Result<ObserverCut> {
        self.reader.capture_cut().await
    }

    /// Recheck the session's identity, adopting a log first seen absent,
    /// without reading any entry and without changing the initial cut.
    pub async fn refresh_identity(&mut self) -> Result<()> {
        self.reader.refresh_identity().await
    }

    pub async fn validate(&self) -> Result<()> {
        self.reader.validate().await
    }

    pub fn live_state(&self) -> &LiveEventState {
        &self.live
    }

    /// Same lower fence as materialized attachment. Equality permits distinct
    /// chunks following the same committed row; after_seq is not an event ID.
    pub fn should_render(&self, envelope: &AdvisoryEnvelope) -> bool {
        self.live.should_render(envelope, self.cut.retained_tail())
    }

    /// Retain an envelope across select cancellation during identity checks.
    /// Missing/recreated known streams fail closed rather than attaching again.
    pub async fn next(&mut self) -> Result<Option<AdvisoryEnvelope>> {
        loop {
            if self.pending.is_none() {
                let Some(message) = self.subscriber.next().await else {
                    return Ok(None);
                };
                match AdvisoryEnvelope::from_bytes(&message.payload) {
                    Ok(envelope) => self.pending = Some(envelope),
                    Err(error) => {
                        log::warn!("skipping malformed NATS advisory payload: {error:#}");
                        continue;
                    }
                }
            }
            // Also adopts an initially absent stream under the original
            // metadata identity, but never widens the original gate/cut.
            // Reads no entries, so a cohort session's advisories never fetch
            // its tail.
            self.reader.refresh_identity().await?;
            return Ok(self.pending.take());
        }
    }
}
