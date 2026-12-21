// SPDX-License-Identifier: MIT OR Apache-2.0

//! Marking when the bucket fails after the listing, and a mark landing between a
//! wake's stage and commit.

use super::super::{admission, outcomes, Env};
use super::{pr, settle};
use async_trait::async_trait;
use chrono::Duration;
use harnx_blob_store::pr_watches::{PrWatches, PR_WATCHES_BUCKET};
use harnx_github_pr_tools::{
    poller::{BatchDelivery, PollOutcome},
    watch::{Clock, ManualClock},
    webhook::{mark_due, mark_listed, MarkOutcome},
};
use harnx_session_delivery::{DeliveryOutcome, DeliveryTarget, SessionDelivery};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

#[tokio::test]
async fn a_write_failing_after_the_listing_reports_the_delivery_unavailable() {
    let env = Env::start().await;
    let session = env.session().await;
    env.watch(&session).await;
    let listed = env.stored().await;
    // The bucket goes away between the listing and the write.
    env.js.delete_key_value(PR_WATCHES_BUCKET).await.unwrap();

    let watches = PrWatches::new(&env.js);
    let outcome = mark_listed(&watches, listed, &[pr("o", "r", 7)], env.now(), settle()).await;
    assert_eq!(
        outcome,
        MarkOutcome {
            matched: 1,
            marked: 0,
            unavailable: true,
        }
    );
}

/// Real delivery that marks the watch due (as a webhook would) before its first append,
/// so the mark lands after the wake staged the batch and before it commits it.
struct MarksBeforeAppend {
    inner: SessionDelivery,
    watches: PrWatches,
    clock: Arc<ManualClock>,
    marked: AtomicBool,
}

#[async_trait]
impl BatchDelivery for MarksBeforeAppend {
    fn jetstream(&self) -> &async_nats::jetstream::Context {
        self.inner.jetstream()
    }

    async fn deliver_text(
        &self,
        target: &DeliveryTarget,
        id: &str,
        text: &str,
    ) -> anyhow::Result<DeliveryOutcome> {
        if !self.marked.swap(true, Ordering::SeqCst) {
            let outcome = mark_due(
                &self.watches,
                &[pr("o", "r", 7)],
                self.clock.now(),
                settle(),
            )
            .await
            .unwrap();
            assert_eq!(outcome.marked, 1, "the staged record is scheduled later");
        }
        self.inner.deliver_text(target, id, text).await
    }
}

#[tokio::test]
async fn a_mark_between_stage_and_commit_redelivers_the_batch_once() {
    let env = Env::start().await;
    let session = env.session().await;
    env.watch(&session).await;
    env.comment(9001, "new activity");
    env.advance(Duration::minutes(16));
    let poller = env.poller_with(Arc::new(MarksBeforeAppend {
        inner: env.delivery(),
        watches: PrWatches::new(&env.js),
        clock: env.clock.clone(),
        marked: AtomicBool::new(false),
    }));

    assert_eq!(outcomes(&poller).await, [PollOutcome::Conflict]);
    let staged = env.only().await.watch;
    let pending = staged.pending.as_ref().expect("the batch stays staged");
    assert_eq!(staged.next_poll_at, env.now() + settle());
    assert_eq!(
        env.prompts(&session).await.len(),
        1,
        "the batch was appended"
    );

    env.advance(settle());
    // The wake finishes the staged batch first, then its own fetch finds nothing new.
    assert_eq!(outcomes(&poller).await, [PollOutcome::Unchanged]);
    let prompts = env.prompts(&session).await;
    assert_eq!(
        prompts.len(),
        1,
        "the redelivery replayed the stored prompt"
    );
    assert_eq!(prompts[0].0, admission(&staged, pending.batch_seq));
    let committed = env.only().await.watch;
    assert!(committed.pending.is_none());
    assert_eq!(committed.batch_seq, pending.batch_seq + 1);
}
