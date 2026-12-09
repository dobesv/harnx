use crate::{
    nats_session::{
        completion::{bounded_refresh, MAX_READ_FAILURES, POLL_INTERVAL},
        NatsSession, SessionLeaseWatchdog,
    },
    nats_session_log::DurableObserver,
    observer_replay::ReplayPlan,
};
use anyhow::{Context, Result};

pub(super) struct ObservedUpdate {
    pub plan: ReplayPlan,
    pub orphaned: Option<String>,
}

pub(super) struct ObservedPoller {
    pub session: NatsSession,
    pub reader: DurableObserver,
    pub plan: ReplayPlan,
    pub watchdog: SessionLeaseWatchdog,
}

impl ObservedPoller {
    pub async fn poll(&mut self) -> Result<ObservedUpdate> {
        let mut attempt = 0;
        loop {
            attempt += 1;
            tokio::time::sleep(POLL_INTERVAL).await;
            let read = bounded_refresh(async {
                let cut = self.reader.capture_cut().await?;
                self.plan.advance(cut).await?;
                Ok(self
                    .watchdog
                    .check(&self.session.jetstream, &self.session.storage_key)
                    .await)
            })
            .await;
            match read {
                Ok(orphaned) => {
                    return Ok(ObservedUpdate {
                        plan: self.plan.clone(),
                        orphaned,
                    })
                }
                Err(error) => {
                    log::warn!("session completion read failed: session_id={} attempt={attempt}/{MAX_READ_FAILURES} error={error:#}", self.session.storage_key);
                    if attempt == MAX_READ_FAILURES {
                        return Err(error).with_context(|| format!(
                            "Cannot confirm completion of session '{}': NATS session log remained unavailable after {MAX_READ_FAILURES} attempts; execution may still be running. Inspect this session before retrying", self.session.storage_key));
                    }
                }
            }
        }
    }
}
// A failed advisory-frontier read has the same retry budget as completion polls.
// No output crosses an unvalidated frontier, and retries keep the pinned identity.
pub(super) async fn refresh_frontier(plan: &mut ReplayPlan) -> Result<()> {
    let mut attempt = 0;
    loop {
        attempt += 1;
        let result = bounded_refresh(async {
            let mut reader = plan.cut().durable_observer();
            plan.advance(reader.capture_cut().await?).await
        })
        .await;
        match result {
            Ok(()) => return Ok(()),
            Err(error) if attempt == MAX_READ_FAILURES => return Err(error),
            Err(error) => log::warn!(
                "advisory frontier read failed ({attempt}/{MAX_READ_FAILURES}): {error:#}"
            ),
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}
