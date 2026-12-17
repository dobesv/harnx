// SPDX-License-Identifier: MIT OR Apache-2.0

//! Stage, deliver and commit one batch, and finish a batch an earlier wake staged.

use super::{PollOutcome, Poller};
use anyhow::{Context, Result};
use harnx_blob_store::pr_watches::{PendingBatch, PrWatch, StoredPrWatch};
use harnx_session_delivery::{DeliveryOutcome, DeliveryRoute, DeliveryTarget};

/// Where the poll goes after a pending batch was looked at.
pub(super) enum Step {
    /// The batch was committed; carry on with the updated record.
    Continue(Box<StoredPrWatch>),
    /// This wake is done with the watch.
    Done(PollOutcome),
}

/// The admission id of `watch`'s batch `batch_seq`. A new generation (a new watch after
/// unwatch, or after the session was recreated) never reuses an id.
pub fn admission_id(watch: &PrWatch, batch_seq: u64) -> String {
    format!("ghpr-watch-{}-{batch_seq}", watch.generation)
}

fn target(watch: &PrWatch) -> Result<DeliveryTarget> {
    let route: DeliveryRoute =
        serde_json::from_value(watch.route.clone()).context("stored delivery route")?;
    Ok(DeliveryTarget {
        storage_key: watch.storage_key.clone(),
        session_id: watch.session_id.clone(),
        agent: watch.agent.clone(),
        session_created_at: watch.session_created_at,
        route,
    })
}

impl Poller {
    /// Write `pending` into the record, then deliver it.
    pub(super) async fn stage_and_deliver(
        &self,
        stored: StoredPrWatch,
        pending: PendingBatch,
    ) -> Result<PollOutcome> {
        let mut watch = stored.watch;
        watch.next_poll_at = pending.next_poll_at_after;
        watch.last_error = None;
        watch.pending = Some(pending.clone());
        let Some(revision) = self.update(&watch, stored.revision).await? else {
            return Ok(PollOutcome::Conflict);
        };
        self.deliver_staged(StoredPrWatch { watch, revision }, &pending)
            .await
    }

    /// Deliver `pending`, which `staged` already holds, and commit it.
    pub(super) async fn deliver_staged(
        &self,
        staged: StoredPrWatch,
        pending: &PendingBatch,
    ) -> Result<PollOutcome> {
        Ok(match self.deliver(staged, pending).await? {
            Step::Continue(_) => PollOutcome::Delivered,
            Step::Done(outcome) => outcome,
        })
    }

    /// Finish a batch an earlier wake staged by delivering it again. If it already
    /// reached the session, the same admission id replays the stored prompt instead of
    /// appending a second one, and the activation is published again: the earlier
    /// wake may have been cut off between the append and the activation, and a worker
    /// ignores an activation for a prompt it already answered. An expired watch is
    /// dropped without delivering.
    pub(super) async fn resolve_pending(
        &self,
        stored: StoredPrWatch,
        pending: PendingBatch,
    ) -> Result<Step> {
        if self.deps.clock.now() >= stored.watch.expires_at {
            return Ok(Step::Done(
                self.delete(&stored, PollOutcome::Expired).await?,
            ));
        }
        self.deliver(stored, &pending).await
    }

    async fn deliver(&self, stored: StoredPrWatch, pending: &PendingBatch) -> Result<Step> {
        let target = match target(&stored.watch) {
            Ok(target) => target,
            Err(error) => return self.hold(&stored, format!("{error:#}")).await,
        };
        let id = admission_id(&stored.watch, pending.batch_seq);
        match self
            .deps
            .delivery
            .deliver_text(&target, &id, &pending.text)
            .await
        {
            Ok(DeliveryOutcome::Enqueued {
                activation_error, ..
            }) => {
                if let Some(error) = activation_error {
                    log::warn!(
                        "PR watch {}: batch {id} stored but activation failed: {error}",
                        stored.watch.key()
                    );
                }
                self.commit(stored, pending).await
            }
            Ok(DeliveryOutcome::Missing | DeliveryOutcome::Recreated) => Ok(Step::Done(
                self.delete(&stored, PollOutcome::SessionGone).await?,
            )),
            Err(error) => {
                self.hold(&stored, format!("delivering batch {id}: {error:#}"))
                    .await
            }
        }
    }

    /// Keep the staged batch for the next wake and record why it didn't land. A record
    /// that can't be decoded (say, a corrupt route) stays until a renewal rewrites it or
    /// it expires; other watches carry on.
    async fn hold(&self, stored: &StoredPrWatch, error: String) -> Result<Step> {
        log::warn!("PR watch {}: delivery failed: {error}", stored.watch.key());
        let mut watch = stored.watch.clone();
        watch.last_error = Some(format!("delivery failed: {error}"));
        // Best effort: the pending batch is retried either way.
        let _ = self.update(&watch, stored.revision).await?;
        Ok(Step::Done(PollOutcome::DeliveryPending))
    }

    /// Advance past a delivered batch. A renewal that happened meanwhile keeps its
    /// expiry and an earlier next poll; a terminal batch ends the watch.
    async fn commit(&self, stored: StoredPrWatch, pending: &PendingBatch) -> Result<Step> {
        if pending.terminal {
            return Ok(Step::Done(self.delete(&stored, PollOutcome::Ended).await?));
        }
        let mut watch = stored.watch;
        watch.cursors = pending.cursors_after.clone();
        watch.last_activity_at = watch.last_activity_at.max(pending.last_activity_at_after);
        watch.next_poll_at = watch.next_poll_at.min(pending.next_poll_at_after);
        watch.pending = None;
        watch.batch_seq = pending.batch_seq + 1;
        watch.last_error = None;
        Ok(match self.update(&watch, stored.revision).await? {
            Some(revision) => Step::Continue(Box::new(StoredPrWatch { watch, revision })),
            None => Step::Done(PollOutcome::Conflict),
        })
    }
}
