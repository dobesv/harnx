// SPDX-License-Identifier: MIT OR Apache-2.0

//! Sends a review's deliveries one at a time, and drops those that a newer one replaced.
//!
//! Each submit spawns its own delivery task, and a plan delivery reads every commented item
//! before it sends, so a task for an older submit can be ready to send after a newer one. What
//! happens then depends on the review:
//!
//! - In a review with a ledger, each prompt has only what its own submission sent, so none can
//!   replace another and all go out ([`Reserved::turn`]). They can arrive out of order. Each gives
//!   its submission number and says that `reviews_feedback` is authoritative.
//! - In a review without one, every prompt lists all reviewers' current selections at its
//!   revision, so once a newer revision has gone out an older one only repeats stale feedback:
//!   [`Reserved::admit`] drops it. The rest of this comment is about these.
//!
//! A review's stored revision only grows, across generations too (a reopened review is a new
//! write to the same key), so the last delivered revision is all a target needs. A revision
//! is recorded only once a prompt reached a session ([`Admitted::delivered`]): a delivery
//! that failed everywhere doesn't block an older one still on its way. Deliveries start only
//! when a selection changes, so a revision bumped by an unrelated edit never blocks a later
//! delivery. The order lives in this process: hosted instances running side by side each
//! order only their own deliveries.
//!
//! A delivery task reserves its target ([`Fence::reserve`]) when it is spawned, before it
//! reads plan items, and keeps the reservation until it has sent or been dropped. Pruning
//! forgets only targets no task holds, so a newer revision's record can't be forgotten while
//! an older task for the same review is still preparing its prompt. Reserving doesn't wait:
//! item reads for one review still run side by side, and only admission and sending are
//! serialized.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex as SyncMutex},
};
use tokio::sync::{Mutex, OwnedMutexGuard};

/// Targets remembered before idle entries are pruned.
pub(super) const PRUNE_AT: usize = 1024;

/// The revision last delivered to one review target. Submissions to a review with a ledger don't
/// change it.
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

/// A delivery task's hold on its target, from when the task is spawned until it has sent.
/// While any task holds one, the target's record isn't pruned.
pub(super) struct Reserved {
    key: String,
    slot: Arc<Mutex<Last>>,
}

impl Reserved {
    /// The target's name, for logs.
    pub(super) fn key(&self) -> &str {
        &self.key
    }

    /// Waits for any delivery to this target already sending. The next one waits until the
    /// returned guard is dropped.
    pub(super) async fn turn(self) -> impl Send {
        self.slot.lock_owned().await
    }

    /// Waits for any delivery to this target already sending, then admits this one unless
    /// `revision` or a later one was already delivered, which it logs.
    pub(super) async fn admit(self, revision: u64) -> Option<Admitted> {
        let last = self.slot.lock_owned().await;
        if let Some(delivered) = *last {
            if delivered >= revision {
                eprintln!(
                    "harnx-review delivery skipped: {} revision {revision} is superseded by \
                     revision {delivered}",
                    self.key
                );
                return None;
            }
        }
        Some(Admitted { last, revision })
    }
}

impl Fence {
    /// Reserves `key` for a delivery task without waiting.
    pub(super) fn reserve(&self, key: &str) -> Reserved {
        let mut targets = self
            .targets
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if targets.len() >= PRUNE_AT {
            // An entry no task holds only remembers a revision. Once 1024 are kept, those are
            // forgotten; a task for an older revision of one of them would have to be spawned
            // after that, which a submit committed before the newer one almost never is.
            targets.retain(|_, slot| Arc::strong_count(slot) > 1);
        }
        let slot = Arc::clone(targets.entry(key.to_owned()).or_default());
        Reserved {
            key: key.to_owned(),
            slot,
        }
    }

    #[cfg(test)]
    pub(super) async fn admit(&self, key: &str, revision: u64) -> Option<Admitted> {
        self.reserve(key).admit(revision).await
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

    #[tokio::test]
    async fn a_reserved_target_keeps_its_record_through_pruning() {
        // An older task reserves its target and is still reading plan items while a newer
        // revision is delivered and enough other reviews go by to prune.
        let fence = Fence::default();
        let older = fence.reserve("plan");
        assert!(deliver(&fence, "plan", 10).await);
        for n in 0..PRUNE_AT {
            assert!(deliver(&fence, &format!("other {n}"), 1).await);
        }
        assert!(older.admit(9).await.is_none());

        // Once nobody holds it, the target is pruned like any other.
        for n in 0..PRUNE_AT {
            assert!(deliver(&fence, &format!("more {n}"), 1).await);
        }
        assert!(!fence.targets.lock().unwrap().contains_key("plan"));
    }
}
