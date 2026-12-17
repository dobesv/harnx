// SPDX-License-Identifier: MIT OR Apache-2.0

//! Keeps a review's deliveries in submission order.
//!
//! Each submit spawns its own delivery task, and a plan delivery reads every commented item
//! before it sends, so a task for an older revision can reach `send` after a newer one. Every
//! prompt lists all reviewers' current selections at its revision, so once a newer revision
//! has gone out an older one only repeats stale feedback: [`Fence::admit`] drops it.
//!
//! A review's stored revision only grows, across generations too (a reopened review is a new
//! write to the same key), so the last delivered revision is all a target needs. A revision
//! is recorded only once a prompt reached a session ([`Admitted::delivered`]): a delivery
//! that failed everywhere doesn't block an older one still on its way. Deliveries start only
//! when a selection changes, so a revision bumped by an unrelated edit never blocks a later
//! delivery. The order lives in this process: hosted instances running side by side each
//! order only their own deliveries.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex as SyncMutex},
};
use tokio::sync::{Mutex, OwnedMutexGuard};

/// Targets remembered before idle entries are pruned.
const PRUNE_AT: usize = 1024;

/// The revision last delivered to one review target.
type Last = Option<u64>;

#[derive(Default)]
pub(super) struct Fence {
    targets: SyncMutex<HashMap<String, Arc<Mutex<Last>>>>,
}

/// An admitted delivery. Holds the target's turn until dropped, so deliveries to one target
/// go out one at a time.
pub(super) struct Admitted {
    last: OwnedMutexGuard<Last>,
    revision: u64,
}

impl Admitted {
    /// Records that this revision reached at least one session.
    pub(super) fn delivered(mut self) {
        *self.last = Some(
            self.last
                .map_or(self.revision, |last| last.max(self.revision)),
        );
    }
}

impl Fence {
    /// Waits for any delivery to `key` already sending, then admits this one unless
    /// `revision` or a later one was already delivered, which it logs.
    pub(super) async fn admit(&self, key: &str, revision: u64) -> Option<Admitted> {
        let last = self.slot(key).lock_owned().await;
        if let Some(delivered) = *last {
            if delivered >= revision {
                eprintln!(
                    "harnx-review delivery skipped: {key} revision {revision} is superseded by \
                     revision {delivered}"
                );
                return None;
            }
        }
        Some(Admitted { last, revision })
    }

    fn slot(&self, key: &str) -> Arc<Mutex<Last>> {
        let mut targets = self
            .targets
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if targets.len() >= PRUNE_AT {
            // Every admission adds an entry, delivered or not, so this map holds one per
            // review seen. An entry nobody holds only remembers a revision; once 1024 are kept,
            // the idle ones are all forgotten, and a late, older delivery for one of those
            // reviews then goes out: one stale prompt at most.
            targets.retain(|_, slot| Arc::strong_count(slot) > 1);
        }
        Arc::clone(targets.entry(key.to_owned()).or_default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn deliver(fence: &Fence, key: &str, revision: u64) -> bool {
        match fence.admit(key, revision).await {
            Some(admitted) => {
                admitted.delivered();
                true
            }
            None => false,
        }
    }

    #[tokio::test]
    async fn an_older_or_repeated_revision_is_dropped_after_a_newer_one() {
        let fence = Fence::default();
        assert!(deliver(&fence, "plan", 6).await);
        assert!(!deliver(&fence, "plan", 5).await);
        assert!(!deliver(&fence, "plan", 6).await);
        assert!(deliver(&fence, "plan", 7).await);
        assert!(deliver(&fence, "other", 1).await);
    }

    #[tokio::test]
    async fn a_late_delivery_from_an_earlier_generation_stays_dropped() {
        // (h, 10) delivered, then a late (g, 6) from before the reopen, then a late (h, 9).
        let fence = Fence::default();
        assert!(deliver(&fence, "plan", 10).await);
        assert!(!deliver(&fence, "plan", 6).await);
        assert!(!deliver(&fence, "plan", 9).await);
    }

    #[tokio::test]
    async fn an_undelivered_revision_does_not_block_an_older_one() {
        let fence = Fence::default();
        drop(fence.admit("plan", 7).await.expect("admitted"));
        assert!(deliver(&fence, "plan", 6).await);
    }

    #[tokio::test]
    async fn a_delivery_waits_for_the_one_sending_to_its_target() {
        let fence = Arc::new(Fence::default());
        let held = fence.admit("plan", 1).await.expect("first admitted");
        let waiting = {
            let fence = Arc::clone(&fence);
            tokio::spawn(async move { fence.admit("plan", 2).await.is_some() })
        };
        tokio::task::yield_now().await;
        assert!(!waiting.is_finished());
        drop(held);
        assert!(waiting.await.expect("join"));
    }

    #[tokio::test]
    async fn idle_targets_are_pruned_and_held_ones_kept() {
        let fence = Fence::default();
        let held = fence.admit("held", 1).await.expect("admitted");
        for n in 0..PRUNE_AT {
            assert!(deliver(&fence, &format!("plan {n}"), 1).await);
        }
        // The last admit found the map full and kept only the held target before adding its
        // own; the pruned targets have forgotten their revision.
        let keys = || {
            let mut keys: Vec<String> = fence.targets.lock().unwrap().keys().cloned().collect();
            keys.sort();
            keys
        };
        assert_eq!(
            keys(),
            vec!["held".to_owned(), format!("plan {}", PRUNE_AT - 1)]
        );
        assert!(deliver(&fence, "plan 0", 1).await);
        drop(held);
    }
}
