// SPDX-License-Identifier: MIT OR Apache-2.0

//! Webhook marking against the watch bucket: which watches a delivery pulls forward,
//! that only `next_poll_at` moves and only earlier, and lost races with the poller.

mod faults;
mod http;

use super::{scheduling::rate_limitable, Env, BRANCH};
use chrono::{DateTime, Duration, Utc};
use harnx_blob_store::pr_watches::StoredPrWatch;
use harnx_github_pr_tools::{
    poller::PollOutcome,
    webhook::{mark_due, mark_listed, MarkOutcome, Target},
};
use std::sync::atomic::Ordering;

fn settle() -> Duration {
    Duration::seconds(15)
}

fn pr(owner: &str, repo: &str, number: u64) -> Target {
    Target::PrNumber {
        owner: owner.into(),
        repo: repo.into(),
        number,
    }
}

fn head(head_owner: &str, base: &str) -> Target {
    Target::PrHead {
        owner: "o".into(),
        repo: "r".into(),
        head_owner: head_owner.into(),
        branch: BRANCH.into(),
        base: base.into(),
    }
}

fn outcome(matched: usize, marked: usize) -> MarkOutcome {
    MarkOutcome {
        matched,
        marked,
        unavailable: false,
    }
}

impl Env {
    async fn mark(&self, targets: &[Target], settle: Duration) -> MarkOutcome {
        mark_due(&self.watches, targets, self.now(), settle)
            .await
            .unwrap()
    }

    /// Rewrites `stored` with `next_poll_at = at`, as a poll scheduling it would.
    async fn reschedule(&self, stored: &StoredPrWatch, at: DateTime<Utc>) -> StoredPrWatch {
        let mut watch = stored.watch.clone();
        watch.next_poll_at = at;
        let revision = self
            .watches
            .update_checked(&watch, stored.revision)
            .await
            .unwrap();
        StoredPrWatch { watch, revision }
    }

    async fn reread(&self, stored: &StoredPrWatch) -> StoredPrWatch {
        self.watches
            .get(&stored.watch.key())
            .await
            .unwrap()
            .expect("the watch is still stored")
    }
}

#[tokio::test]
async fn marking_moves_only_next_poll_at_to_now_plus_settle() {
    let env = Env::start().await;
    let session = env.session().await;
    env.watch(&session).await;
    let before = env.only().await;
    assert_eq!(before.watch.next_poll_at, env.now() + env.settings.active);

    assert_eq!(env.mark(&[pr("o", "r", 7)], settle()).await, outcome(1, 1));

    let after = env.only().await;
    assert_ne!(after.revision, before.revision);
    assert_eq!(after.watch.next_poll_at, env.now() + settle());
    let mut restored = after.watch.clone();
    restored.next_poll_at = before.watch.next_poll_at;
    assert_eq!(restored, before.watch, "only next_poll_at may change");
}

#[tokio::test]
async fn watches_due_by_the_target_are_never_moved_later() {
    let env = Env::start().await;
    let session = env.session().await;
    env.watch(&session).await;
    let stored = env.only().await;

    for due in [
        env.now() - Duration::minutes(5),
        env.now(),
        env.now() + Duration::seconds(10),
        env.now() + settle(),
    ] {
        let rescheduled = env.reschedule(&env.only().await, due).await;
        assert_eq!(env.mark(&[pr("o", "r", 7)], settle()).await, outcome(1, 0));
        let after = env.reread(&stored).await;
        assert_eq!(after, rescheduled, "a watch due at {due} was rewritten");
    }

    let due = env.now() + settle() + Duration::seconds(1);
    env.reschedule(&env.only().await, due).await;
    assert_eq!(env.mark(&[pr("o", "r", 7)], settle()).await, outcome(1, 1));
    assert_eq!(
        env.only().await.watch.next_poll_at,
        env.now() + settle(),
        "a watch due after the target is pulled forward to it"
    );
}

#[tokio::test]
async fn repeated_webhooks_never_postpone_a_due_poll() {
    let env = Env::start().await;
    let session = env.session().await;
    env.watch(&session).await;
    let due = env.now() + Duration::minutes(3);
    env.reschedule(&env.only().await, due).await;
    let long_settle = Duration::minutes(5);

    // A delivery right before every wake, each asking for a poll later than `due`.
    let mut polled_at = None;
    for _ in 0..5 {
        assert_eq!(
            env.mark(&[pr("o", "r", 7)], long_settle).await,
            outcome(1, 0)
        );
        assert_eq!(env.only().await.watch.next_poll_at, due);
        let outcomes = env.wake().await;
        if outcomes != [PollOutcome::NotDue] {
            assert_eq!(outcomes, [PollOutcome::Unchanged]);
            polled_at = Some(env.now());
            break;
        }
        env.advance(Duration::seconds(60));
    }
    assert_eq!(polled_at, Some(due), "the first wake at the due time polls");
}

#[tokio::test]
async fn other_pull_requests_and_repositories_are_untouched() {
    let env = Env::start().await;
    let session = env.session().await;
    env.watch(&session).await;
    let later = env.now() + Duration::hours(1);
    let bound = env.reschedule(&env.only().await, later).await;
    let other = env.session().await;
    let waiting = env.wait_for_branch(&other, None).await;
    let waiting = env.reschedule(&waiting, later).await;

    let unrelated = [pr("o", "r", 8), pr("p", "r", 7), pr("o", "s", 7)];
    assert_eq!(env.mark(&unrelated, settle()).await, outcome(0, 0));
    assert_eq!(env.reread(&bound).await, bound);
    assert_eq!(env.reread(&waiting).await, waiting);

    assert_eq!(env.mark(&[pr("O", "R", 7)], settle()).await, outcome(1, 1));
    assert_eq!(
        env.reread(&waiting).await,
        waiting,
        "a waiting watch has no number"
    );
}

#[tokio::test]
async fn heads_mark_waiting_branch_watches_by_owner_branch_and_base() {
    let env = Env::start().await;
    let later = env.now() + Duration::hours(1);
    let into_main = env.session().await;
    let into_main = env.wait_for_branch(&into_main, Some("main")).await;
    let into_main = env.reschedule(&into_main, later).await;
    let any_base = env.session().await;
    let any_base = env.wait_for_branch(&any_base, None).await;
    let any_base = env.reschedule(&any_base, later).await;

    assert_eq!(
        env.mark(&[head("p", "main")], settle()).await,
        outcome(0, 0)
    );
    let other_branch = Target::PrHead {
        owner: "o".into(),
        repo: "r".into(),
        head_owner: "o".into(),
        branch: "feature-y".into(),
        base: "main".into(),
    };
    assert_eq!(env.mark(&[other_branch], settle()).await, outcome(0, 0));

    assert_eq!(
        env.mark(&[head("o", "develop")], settle()).await,
        outcome(1, 1)
    );
    assert_eq!(env.reread(&into_main).await, into_main);
    assert_eq!(
        env.reread(&any_base).await.watch.next_poll_at,
        env.now() + settle()
    );

    assert_eq!(
        env.mark(&[head("O", "main")], settle()).await,
        outcome(2, 1)
    );
    assert_eq!(
        env.reread(&into_main).await.watch.next_poll_at,
        env.now() + settle()
    );
}

#[tokio::test]
async fn a_watch_matched_by_several_targets_counts_once() {
    let env = Env::start().await;
    let session = env.session().await;
    env.watch(&session).await;
    let other = env.session().await;
    let waiting = env.wait_for_branch(&other, None).await;
    env.reschedule(&waiting, env.now() + Duration::hours(1))
        .await;

    let targets = [
        pr("o", "r", 7),
        pr("O", "r", 7),
        head("o", "main"),
        head("O", "main"),
    ];
    assert_eq!(env.mark(&targets, settle()).await, outcome(2, 2));
}

#[tokio::test]
async fn a_lost_race_rereads_and_still_marks() {
    let env = Env::start().await;
    let session = env.session().await;
    env.watch(&session).await;
    let stale = env.only().await;

    // A renewal writes in between: a later expiry and a new schedule.
    let mut watch = stale.watch.clone();
    watch.expires_at += Duration::days(1);
    watch.next_poll_at = env.now() + Duration::hours(1);
    let revision = env
        .watches
        .update_checked(&watch, stale.revision)
        .await
        .unwrap();

    let marked = mark_listed(
        &env.watches,
        vec![stale.clone()],
        &[pr("o", "r", 7)],
        env.now(),
        settle(),
    )
    .await;
    assert_eq!(marked, outcome(1, 1));
    let after = env.only().await;
    assert_ne!(after.revision, revision);
    assert_eq!(after.watch.next_poll_at, env.now() + settle());
    assert_eq!(
        after.watch.expires_at, watch.expires_at,
        "the fresh record is the one written back"
    );
}

#[tokio::test]
async fn a_lost_race_against_a_failed_poll_writes_nothing() {
    let env = Env::start().await;
    let session = env.session().await;
    env.watch(&session).await;
    let stale = env.only().await;

    // The poller records a failure in between, with its own retry time.
    let mut watch = stale.watch.clone();
    watch.last_error = Some("GitHub answered 502".into());
    watch.next_poll_at = env.now() + Duration::hours(1);
    env.watches
        .update_checked(&watch, stale.revision)
        .await
        .unwrap();
    let failed = env.only().await;

    let marked = mark_listed(
        &env.watches,
        vec![stale],
        &[pr("o", "r", 7)],
        env.now(),
        settle(),
    )
    .await;
    assert_eq!(marked, outcome(1, 0));
    assert_eq!(env.only().await, failed, "the retry time was kept");
}

#[tokio::test]
async fn a_lost_race_against_a_due_record_writes_nothing() {
    let env = Env::start().await;
    let session = env.session().await;
    env.watch(&session).await;
    let stale = env.only().await;
    let due = env.reschedule(&stale, env.now()).await;

    let marked = mark_listed(
        &env.watches,
        vec![stale],
        &[pr("o", "r", 7)],
        env.now(),
        settle(),
    )
    .await;
    assert_eq!(marked, outcome(1, 0));
    assert_eq!(env.only().await, due);
}

#[tokio::test]
async fn a_watch_deleted_before_the_write_is_skipped() {
    let env = Env::start().await;
    let session = env.session().await;
    env.watch(&session).await;
    let stale = env.only().await;
    env.watches
        .delete_checked(&stale.watch, stale.revision)
        .await
        .unwrap();

    let marked = mark_listed(
        &env.watches,
        vec![stale],
        &[pr("o", "r", 7)],
        env.now(),
        settle(),
    )
    .await;
    assert_eq!(marked, outcome(1, 0));
    assert!(env.stored().await.is_empty(), "{:?}", env.stored().await);
}

#[tokio::test]
async fn a_rate_limited_watch_keeps_its_resume_time_until_a_poll_succeeds() {
    let (env, limiting) = rate_limitable().await;
    let session = env.session().await;
    env.watch(&session).await;

    limiting.store(true, Ordering::SeqCst);
    env.advance(Duration::minutes(16));
    let resume = env.now() + Duration::seconds(600);
    assert_eq!(env.wake().await, [PollOutcome::FetchFailed]);
    let limited = env.only().await;
    assert!(limited.watch.last_error.is_some(), "{:?}", limited.watch);
    assert!(limited.watch.next_poll_at >= resume, "{:?}", limited.watch);

    assert_eq!(env.mark(&[pr("o", "r", 7)], settle()).await, outcome(1, 0));
    assert_eq!(
        env.reread(&limited).await,
        limited,
        "a delivery left the rate-limit resume time alone"
    );

    limiting.store(false, Ordering::SeqCst);
    env.advance(limited.watch.next_poll_at - env.now());
    assert_eq!(env.wake().await, [PollOutcome::Unchanged]);
    assert_eq!(env.only().await.watch.last_error, None);
    assert_eq!(env.mark(&[pr("o", "r", 7)], settle()).await, outcome(1, 1));
    assert_eq!(
        env.only().await.watch.next_poll_at,
        env.now() + settle(),
        "after a successful poll deliveries mark the watch again"
    );
}
