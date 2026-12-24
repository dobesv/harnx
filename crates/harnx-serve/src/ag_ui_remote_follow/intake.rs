use super::{
    poll, queue, terminal_after_lease_poll, Delivery, LiveEventState, LocalObserver,
    RemoteFollowTerminal, Run, SessionMetadataStore, SessionObserver, Settlement,
    LEASE_POLL_INTERVAL,
};
use anyhow::Result;
use harnx_runtime::{
    nats_event_sink::{AdvisoryEnvelope, JetstreamContext},
    nats_session::SessionLeaseWatchdog,
    observer_replay::ReplayPlan,
};
use std::sync::{Arc, Mutex};

pub(super) struct AbortOnDrop(pub Option<tokio::task::JoinHandle<()>>);
impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        if let Some(task) = &self.0 {
            task.abort();
        }
    }
}

pub(super) struct Intake {
    pub observer: SessionObserver,
    pub replay: ReplayPlan,
    pub initial: Arc<LocalObserver>,
    pub run: Arc<Run>,
    pub watched: u64,
    pub js: JetstreamContext,
    pub tx: tokio::sync::mpsc::Sender<queue::Envelope>,
    pub credits: queue::Credits,
    pub delivery: Arc<Mutex<Delivery>>,
    pub live: LiveEventState,
}

pub(super) fn spawn(mut intake: Intake) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let result = intake.follow().await;
        // No awaits between selecting an outcome, closing ordinary intake and
        // publishing its cutoff. The sender is dropped on leaving this task.
        let settlement = result.unwrap_or_else(|error| Settlement {
            terminal: RemoteFollowTerminal::Error(format!("Remote follow failed: {error:#}")),
            physical_terminal: None,
            committed_ordinal: 0,
            hydration: None,
        });
        let mut delivery = intake.delivery.lock().expect("remote delivery");
        let mut settlement = settlement;
        settlement.committed_ordinal = delivery.committed_ordinal;
        delivery.settlement = Some(settlement);
    })
}

impl Intake {
    async fn follow(&mut self) -> Result<Settlement> {
        let interrupt_reader = self.replay.cut().durable_observer();
        let stop = poll::interrupt(interrupt_reader, self.watched);
        let live = self.live.clone();
        tokio::select! {
            biased;
            receipt = stop => {
                let (sequence, timeout) = receipt?;
                live.accept_interrupt(sequence);
                live.retire();
                Ok(Settlement {
                    terminal: timeout.map(RemoteFollowTerminal::Error).unwrap_or(RemoteFollowTerminal::Finished),
                    physical_terminal: Some(sequence), committed_ordinal: 0, hydration: None,
                })
            }
            result = self.ordinary() => result,
        }
    }

    /// Watches for a worker to take the prompt, when none had it at attach.
    async fn claim_watchdog(&self) -> Option<SessionLeaseWatchdog> {
        if self.initial.worker_active {
            return None;
        }
        let timeout = std::time::Duration::from_secs(
            self.run.config.data.nats_lease_acquisition_timeout_secs,
        );
        let watchdog = SessionLeaseWatchdog::with_acquisition_timeout(timeout);
        Some(
            watchdog
                .join_turn(&self.js, &self.run.key.storage_key())
                .await,
        )
    }

    // qual:allow(complexity, max_function_lines=67) reason: "One select owns intake and terminal selection; splitting arbitration risks committing after terminal cutoff."
    async fn ordinary(&mut self) -> Result<Settlement> {
        let store = crate::session_access::open_session_metadata_readonly(
            &self.run.config,
            self.run.key.cluster(),
        )
        .await?
        .ok_or_else(|| anyhow::anyhow!("Session metadata missing"))?;
        let mut watchdog = self.claim_watchdog().await;
        let mut absent = 0;
        let mut tick = tokio::time::interval(LEASE_POLL_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut pending: Option<(AdvisoryEnvelope, usize)> = None;
        loop {
            let credits = self.credits.clone();
            let cost = pending.as_ref().map_or(0, |(_, size)| *size);
            tokio::select! {
                biased;
                _ = credits.released() => {}
                _ = self.tx.closed() => return Ok(self.settlement(RemoteFollowTerminal::Finished, None, false)),
                _ = tick.tick() => {
                    if let Some((terminal, physical)) = self.discover(&store).await? {
                        let hydrate = terminal == RemoteFollowTerminal::Finished;
                        return Ok(self.settlement(terminal, physical, hydrate));
                    }
                    let leased = harnx_runtime::nats_lease::session_has_active_lease(&self.js, &self.run.key.storage_key()).await?;
                    if leased { watchdog = None; }
                    if let Some(watchdog) = &mut watchdog {
                        if let Some(error) = watchdog.check(&self.js, &self.run.key.storage_key()).await {
                            return Ok(self.settlement(RemoteFollowTerminal::Error(error), None, false));
                        }
                    } else if let Some(terminal) = terminal_after_lease_poll(&mut absent, leased) {
                        return Ok(self.settlement(terminal, None, false));
                    }
                }
                credit = credits.acquire(cost), if pending.as_ref().is_some_and(|(envelope, _)| envelope.after_seq <= self.replay.cut().upper_sequence()) => {
                    let (advisory, _) = pending.take().expect("pending envelope");
                    let mut delivery = self.delivery.lock().expect("remote delivery");
                    delivery.committed_ordinal += 1;
                    let ordinal = delivery.committed_ordinal;
                    self.tx.try_send(queue::Envelope { advisory, ordinal, _credit: credit })
                        .map_err(|_| anyhow::anyhow!("Remote envelope receiver closed"))?;
                }
                envelope = self.observer.next_advisory(), if pending.is_none() && credits.accepts_intake() => {
                    let Some(envelope) = envelope? else {
                        return Ok(self.settlement(RemoteFollowTerminal::Finished, None, false));
                    };
                    // An ahead-of-cut stamp is never allowed past a terminal
                    // hidden between discovery and that stamp.
                    if envelope.after_seq > self.replay.cut().upper_sequence() {
                        if let Some((terminal, physical)) = self.discover(&store).await? {
                            let hydrate = terminal == RemoteFollowTerminal::Finished;
                            return Ok(self.settlement(terminal, physical, hydrate));
                        }
                        // Keep one ahead-of-frontier envelope pending while
                        // bounded polling validates it. No drop/disconnect
                        // policy is added for a delayed durable frontier.
                    }
                    let size = queue::bytes(&envelope)?;
                    pending = Some((envelope, size));
                }
            }
        }
    }

    // qual:allow(complexity, error_handling) reason: "Poisoned delivery or credit state is fatal; never continue with a partially changed output fence."
    async fn discover(
        &mut self,
        store: &SessionMetadataStore,
    ) -> Result<Option<(RemoteFollowTerminal, Option<u64>)>> {
        let cut = self.observer.capture_cut().await?;
        if cut.upper_sequence() != self.replay.cut().upper_sequence() {
            self.replay.advance(cut).await?;
            {
                let mut delivery = self.delivery.lock().expect("remote delivery");
                delivery.discovered_sequence = self.replay.cut().upper_sequence();
                log::debug!(target: "harnx_observer_resources", "observer_resource discovered_sequence={} delivered_sequence={}", delivery.discovered_sequence, delivery.delivered_sequence);
            }
            let attention = self.replay.metadata().attention_sequence;
            if attention > 0 {
                if let Err(error) = store
                    .bump_attention(&self.run.key.storage_key(), attention)
                    .await
                {
                    log::warn!("failed to reconcile remote observer attention: {error:#}");
                }
            }
        }
        poll::terminal(&self.replay, self.watched).await
    }

    fn settlement(
        &self,
        terminal: RemoteFollowTerminal,
        physical_terminal: Option<u64>,
        hydrate: bool,
    ) -> Settlement {
        Settlement {
            terminal,
            physical_terminal,
            committed_ordinal: 0,
            // Freeze the FULL successful settling poll, not T or a run-filtered
            // view. Later prompt and post-T rows already read belong to it.
            hydration: hydrate.then(|| Arc::new(self.replay.clone())),
        }
    }
}
