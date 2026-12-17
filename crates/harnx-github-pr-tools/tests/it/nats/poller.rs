// SPDX-License-Identifier: MIT OR Apache-2.0

//! Delivery, crash safety and leadership.

use super::{admission, notified, outcomes, Env, HEAD, PR_URL};
use crate::mock::query_value;
use async_trait::async_trait;
use chrono::Duration;
use harnx_github_pr_tools::poller::BatchDelivery;
use harnx_github_pr_tools::poller::{
    leader::{lead_once, Term},
    PollOutcome,
};
use harnx_session_delivery::{DeliveryOutcome, DeliveryTarget, SessionDelivery};
use serde_json::json;
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc,
};
use tokio_util::sync::CancellationToken;

fn due() -> Duration {
    Duration::minutes(16)
}

#[tokio::test]
async fn one_batch_is_one_user_row_and_one_activation_and_quiet_polls_append_nothing() {
    let env = Env::start().await;
    let session = env.session().await;
    assert_eq!(env.watch(&session).await["status"], "watching");
    assert_eq!(env.wake().await, [PollOutcome::NotDue]);
    env.advance(due());
    assert_eq!(env.wake().await, [PollOutcome::Unchanged]);
    assert!(env.prompts(&session).await.is_empty());

    env.comment(1, "please rebase");
    env.comment(2, "and fix the lint");
    let mut notify = env.subscribe_notify().await;
    env.advance(due());
    assert_eq!(env.wake().await, [PollOutcome::Delivered]);
    let prompts = env.prompts(&session).await;
    assert_eq!(prompts.len(), 1, "{prompts:?}");
    let watch = env.only().await.watch;
    assert_eq!(prompts[0].0, admission(&watch, 0));
    assert!(prompts[0].1.contains("please rebase"), "{}", prompts[0].1);
    assert!(
        prompts[0].1.contains("and fix the lint"),
        "{}",
        prompts[0].1
    );
    assert!(
        notified(&mut notify).await,
        "the worker's activation subject got nothing"
    );
    assert_eq!(watch.batch_seq, 1);
    assert!(watch.pending.is_none());

    env.advance(due());
    assert_eq!(env.wake().await, [PollOutcome::Unchanged]);
    assert_eq!(env.prompts(&session).await.len(), 1);
}

#[tokio::test]
async fn a_batch_appended_before_a_crash_is_committed_without_a_duplicate() {
    let env = Env::start().await;
    let session = env.session().await;
    env.watch(&session).await;
    let staged = env.stage("batch zero", env.now() + due()).await;
    env.append_without_commit(&staged.watch).await;
    // The crash may have come before the activation was published.
    let mut notify = env.subscribe_notify().await;

    assert_eq!(env.wake().await, [PollOutcome::Delivered]);
    assert!(
        notified(&mut notify).await,
        "recovery activates the session again"
    );
    let prompts = env.prompts(&session).await;
    assert_eq!(
        prompts,
        [(admission(&staged.watch, 0), "batch zero".into())]
    );
    let watch = env.only().await.watch;
    assert!(watch.pending.is_none());
    assert_eq!(watch.batch_seq, 1);
}

#[tokio::test]
async fn a_staged_batch_that_never_reached_the_session_is_delivered_once() {
    let env = Env::start().await;
    let session = env.session().await;
    env.watch(&session).await;
    let staged = env.stage("batch zero", env.now() + due()).await;

    assert_eq!(env.wake().await, [PollOutcome::Delivered]);
    assert_eq!(env.wake().await, [PollOutcome::NotDue]);
    let prompts = env.prompts(&session).await;
    assert_eq!(
        prompts,
        [(admission(&staged.watch, 0), "batch zero".into())]
    );
}

/// Real delivery whose appends fail while `failing` is set.
struct Flaky {
    inner: SessionDelivery,
    failing: AtomicBool,
    appended: AtomicUsize,
}

#[async_trait]
impl BatchDelivery for Flaky {
    fn jetstream(&self) -> &async_nats::jetstream::Context {
        self.inner.jetstream()
    }

    async fn deliver_text(
        &self,
        target: &DeliveryTarget,
        id: &str,
        text: &str,
    ) -> anyhow::Result<DeliveryOutcome> {
        anyhow::ensure!(
            !self.failing.load(Ordering::SeqCst),
            "broker refused the append"
        );
        self.appended.fetch_add(1, Ordering::SeqCst);
        self.inner.deliver_text(target, id, text).await
    }
}

/// Real delivery whose first append panics.
struct PanicsOnce {
    inner: SessionDelivery,
    panicked: AtomicBool,
}

#[async_trait]
impl BatchDelivery for PanicsOnce {
    fn jetstream(&self) -> &async_nats::jetstream::Context {
        self.inner.jetstream()
    }

    async fn deliver_text(
        &self,
        target: &DeliveryTarget,
        id: &str,
        text: &str,
    ) -> anyhow::Result<DeliveryOutcome> {
        if !self.panicked.swap(true, Ordering::SeqCst) {
            panic!("delivery blew up");
        }
        self.inner.deliver_text(target, id, text).await
    }
}

#[tokio::test]
async fn a_watch_whose_poll_panics_is_deferred_without_stopping_the_others() {
    let env = Env::start().await;
    let first = env.session().await;
    let second = env.session().await;
    env.watch(&first).await;
    env.watch(&second).await;
    let poller = env.poller_with(Arc::new(PanicsOnce {
        inner: env.delivery(),
        panicked: AtomicBool::new(false),
    }));
    env.comment(1, "news");
    env.advance(due());

    // One watch panics in delivery; the other is still polled in the same wake.
    assert_eq!(outcomes(&poller).await, [PollOutcome::Delivered]);
    let mut prompted = 0;
    let mut failed = Vec::new();
    for session in [&first, &second] {
        if env.prompts(session).await.len() == 1 {
            prompted += 1;
            continue;
        }
        let watch = env
            .watches
            .list_for_session(&session.storage_key)
            .await
            .unwrap()
            .remove(0)
            .watch;
        failed.push(watch);
    }
    assert_eq!(prompted, 1);
    let [failed] = &failed[..] else {
        panic!("expected one failed watch, got {failed:?}")
    };
    let error = failed.last_error.clone().unwrap_or_default();
    assert!(
        error.contains("poll failed unexpectedly: delivery blew up"),
        "{error}"
    );
    // Deferred by the active interval, so a record that always panics isn't fetched
    // on every wake.
    assert!(failed.next_poll_at > env.now(), "{:?}", failed.next_poll_at);
    assert!(
        failed.pending.is_some(),
        "the batch staged before the panic is kept"
    );

    // The staged batch is retried on the next wake, as after a failed delivery, and
    // lands once; nothing is fetched since neither watch is due.
    env.mock.clear();
    let mut next = outcomes(&poller).await;
    next.sort_by_key(|outcome| outcome.label());
    assert_eq!(next, [PollOutcome::Delivered, PollOutcome::NotDue]);
    assert!(env.mock.hits().is_empty(), "{:?}", env.mock.hits());
    for session in [&first, &second] {
        assert_eq!(env.prompts(session).await.len(), 1);
    }
}

#[tokio::test]
async fn a_failed_delivery_keeps_the_batch_and_skips_the_fetch_until_it_lands() {
    let env = Env::start().await;
    let session = env.session().await;
    env.watch(&session).await;
    let flaky = Arc::new(Flaky {
        inner: env.delivery(),
        failing: AtomicBool::new(true),
        appended: AtomicUsize::new(0),
    });
    let poller = env.poller_with(flaky.clone());
    env.comment(1, "please rebase");
    env.advance(due());
    assert_eq!(outcomes(&poller).await, [PollOutcome::DeliveryPending]);
    let held = env.only().await.watch;
    assert!(held.pending.is_some(), "the staged batch is kept");
    let error = held.last_error.clone().unwrap_or_default();
    assert!(error.starts_with("delivery failed:"), "{error}");
    assert!(error.contains("broker refused the append"), "{error}");

    // Still failing, and due again: the batch is retried, GitHub isn't asked.
    env.advance(due());
    env.mock.clear();
    assert_eq!(outcomes(&poller).await, [PollOutcome::DeliveryPending]);
    assert!(env.mock.hits().is_empty(), "{:?}", env.mock.hits());
    assert!(env.only().await.watch.pending.is_some());
    assert!(env.prompts(&session).await.is_empty());

    flaky.failing.store(false, Ordering::SeqCst);
    // The batch lands; the same wake may then poll, as the watch is due again.
    let recovered = outcomes(&poller).await;
    assert!(
        matches!(
            recovered[..],
            [PollOutcome::Delivered | PollOutcome::Unchanged]
        ),
        "{recovered:?}"
    );
    let watch = env.only().await.watch;
    assert!(watch.pending.is_none());
    assert!(watch.last_error.is_none());
    assert_eq!(watch.batch_seq, 1);
    env.advance(due());
    outcomes(&poller).await;
    let prompts = env.prompts(&session).await;
    assert_eq!(prompts.len(), 1, "{prompts:?}");
    assert_eq!(prompts[0].0, admission(&held, 0));
    assert!(prompts[0].1.contains("please rebase"));
    assert_eq!(flaky.appended.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn an_unreadable_stored_route_holds_its_watch_without_blocking_others() {
    let env = Env::start().await;
    let broken = env.session().await;
    let healthy = env.session().await;
    env.watch(&broken).await;
    // Next poll well after the renewal's, so committing doesn't fetch the comment too.
    let staged = env.stage("batch zero", env.now() + Duration::days(1)).await;
    let mut corrupt = staged.watch.clone();
    corrupt.route = json!({"kind": "carrier_pigeon"});
    env.watches
        .update_checked(&corrupt, staged.revision)
        .await
        .unwrap();
    env.watch(&healthy).await;
    env.comment(1, "news");
    env.advance(due());

    let mut outcomes = env.wake().await;
    outcomes.sort_by_key(|outcome| outcome.label());
    assert_eq!(
        outcomes,
        [PollOutcome::Delivered, PollOutcome::DeliveryPending]
    );
    assert_eq!(env.prompts(&healthy).await.len(), 1);
    assert!(env.prompts(&broken).await.is_empty());
    let held = env
        .watches
        .list_for_session(&broken.storage_key)
        .await
        .unwrap()
        .remove(0)
        .watch;
    assert!(held.pending.is_some());
    let error = held.last_error.unwrap_or_default();
    assert!(error.contains("stored delivery route"), "{error}");

    // Registering again rewrites the route, and the held batch goes out once.
    env.watch(&broken).await;
    env.wake().await;
    let prompts = env.prompts(&broken).await;
    assert_eq!(
        prompts,
        [(admission(&staged.watch, 0), "batch zero".into())]
    );
}

#[tokio::test]
async fn a_renewal_while_a_batch_is_pending_keeps_its_expiry_and_earlier_poll() {
    let env = Env::start().await;
    let session = env.session().await;
    env.watch(&session).await;
    env.stage("batch zero", env.now() + Duration::days(2)).await;
    env.advance(Duration::days(1));
    let renewed = env.watch(&session).await;
    assert_eq!(renewed["status"], "renewed");
    let after_renewal = env.only().await.watch;
    assert!(
        after_renewal.pending.is_some(),
        "renewal keeps the pending batch"
    );

    assert_eq!(env.wake().await, [PollOutcome::Delivered]);
    let watch = env.only().await.watch;
    assert_eq!(watch.expires_at, after_renewal.expires_at);
    assert_eq!(watch.expires_at, env.now() + env.settings.ttl);
    assert_eq!(watch.next_poll_at, after_renewal.next_poll_at);
    assert_eq!(watch.next_poll_at, env.now() + env.settings.active);
    assert_eq!(env.prompts(&session).await.len(), 1);
}

#[tokio::test]
async fn an_expired_watch_with_a_pending_batch_is_deleted_without_delivering() {
    let env = Env::start().await;
    let session = env.session().await;
    env.watch(&session).await;
    env.stage("batch zero", env.now() + due()).await;
    env.advance(env.settings.ttl + Duration::seconds(1));
    assert_eq!(env.wake().await, [PollOutcome::Expired]);
    assert!(env.stored().await.is_empty());
    assert!(env.prompts(&session).await.is_empty());
}

#[tokio::test]
async fn unwatch_then_watch_again_starts_a_new_generation() {
    let env = Env::start().await;
    let session = env.session().await;
    env.watch(&session).await;
    env.comment(1, "first");
    env.advance(due());
    assert_eq!(env.wake().await, [PollOutcome::Delivered]);
    let first = env.only().await.watch;
    env.call(
        &session,
        "unwatch_pull_request",
        json!({ "pr_url": PR_URL }),
    )
    .await
    .unwrap();
    assert!(env.stored().await.is_empty());

    env.watch(&session).await;
    let second = env.only().await.watch;
    assert_ne!(first.generation, second.generation);
    assert_eq!(second.batch_seq, 0);
    env.comment(2, "second");
    env.advance(due());
    assert_eq!(env.wake().await, [PollOutcome::Delivered]);
    let ids: Vec<String> = env
        .prompts(&session)
        .await
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(ids, [admission(&first, 0), admission(&second, 0)]);
}

#[tokio::test]
async fn only_the_lease_holder_polls_and_a_new_leader_finishes_a_pending_batch_once() {
    let env = Env::start().await;
    let session = env.session().await;
    env.watch(&session).await;
    let staged = env.stage("batch zero", env.now() + due()).await;
    // The old leader appended the batch and died before committing it.
    env.append_without_commit(&staged.watch).await;

    let first = env.leader(std::time::Duration::from_secs(3600));
    let shutdown = CancellationToken::new();
    let stop = shutdown.clone();
    let leading = tokio::spawn(async move {
        let term = lead_once(&first, "replica-a", &stop).await;
        (term.unwrap(), first)
    });
    // Replica A wins the lease and runs its first wake right away.
    for _ in 0..100 {
        if env.only().await.watch.pending.is_none() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(
        env.only().await.watch.pending.is_none(),
        "the leader resolved the batch"
    );
    assert_eq!(env.prompts(&session).await.len(), 1, "no duplicate row");

    let standby = CancellationToken::new();
    let term = lead_once(
        &env.leader(std::time::Duration::from_secs(3600)),
        "replica-b",
        &standby,
    )
    .await
    .unwrap();
    assert_eq!(term, Term::Standby);

    shutdown.cancel();
    let (term, _) = leading.await.unwrap();
    assert_eq!(term, Term::Released);
    let next = env.stage("batch one", env.now() + due()).await;
    let shutdown = CancellationToken::new();
    let stop = shutdown.clone();
    let second = env.leader(std::time::Duration::from_secs(3600));
    let leading =
        tokio::spawn(async move { lead_once(&second, "replica-b", &stop).await.unwrap() });
    for _ in 0..100 {
        if env.prompts(&session).await.len() == 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    shutdown.cancel();
    assert_eq!(leading.await.unwrap(), Term::Released);
    let ids: Vec<String> = env
        .prompts(&session)
        .await
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(
        ids,
        [admission(&staged.watch, 0), admission(&next.watch, 1)]
    );
    let _ = outcomes(&env.poller).await;
    assert_eq!(env.prompts(&session).await.len(), 2);
}

// Branch watches waiting for their pull request.

/// The opening header for PR #7 from `o:feature-x`, before the link.
fn opened(events: &str) -> String {
    format!("[GitHub PR watch] o/r#7: opened from {HEAD}{events} ({PR_URL})")
}

#[tokio::test]
async fn a_waiting_watch_binds_to_its_new_pull_request_with_everything_already_on_it() {
    let env = Env::start().await;
    let session = env.session().await;
    let waiting = env.wait_for_branch(&session, None).await;
    assert_eq!(env.wake().await, [PollOutcome::Unchanged]);
    assert!(env.prompts(&session).await.is_empty());

    env.comment(1, "first look");
    env.open_pull(7, "main");
    env.advance(due());
    assert_eq!(env.wake().await, [PollOutcome::Delivered]);
    let prompts = env.prompts(&session).await;
    assert_eq!(prompts.len(), 1, "{prompts:?}");
    assert_eq!(prompts[0].0, admission(&waiting.watch, 0));
    assert!(
        prompts[0].1.starts_with(&opened(", 1 event so far")),
        "{}",
        prompts[0].1
    );
    assert!(prompts[0].1.contains("first look"), "{}", prompts[0].1);
    let watch = env.only().await.watch;
    assert_eq!(watch.key(), waiting.watch.key());
    assert_eq!(
        (watch.number, watch.pr_url.as_deref()),
        (Some(7), Some(PR_URL))
    );
    assert_eq!(watch.batch_seq, 1);
    assert!(watch.pending.is_none());

    // From here on it's an ordinary watch.
    env.comment(2, "second look");
    env.advance(due());
    assert_eq!(env.wake().await, [PollOutcome::Delivered]);
    let prompts = env.prompts(&session).await;
    assert_eq!(prompts.len(), 2, "{prompts:?}");
    let later = &prompts[1].1;
    assert!(
        later.starts_with("[GitHub PR watch] o/r#7: 1 new event ("),
        "{later}"
    );
    assert!(later.contains("second look") && !later.contains("first look"));
}

#[tokio::test]
async fn an_opening_with_nothing_on_it_still_announces_the_pull_request() {
    let env = Env::start().await;
    let session = env.session().await;
    env.wait_for_branch(&session, None).await;
    env.open_pull(7, "main");
    assert_eq!(env.wake().await, [PollOutcome::Delivered]);
    let prompts = env.prompts(&session).await;
    assert_eq!(prompts.len(), 1, "{prompts:?}");
    assert_eq!(prompts[0].1, opened(""));
    env.advance(due());
    assert_eq!(env.wake().await, [PollOutcome::Unchanged]);
}

#[tokio::test]
async fn the_lookup_asks_only_for_open_pull_requests_from_the_head_into_the_base() {
    let env = Env::start().await;
    let session = env.session().await;
    env.wait_for_branch(&session, Some("release")).await;
    env.open_pull(7, "main");
    assert_eq!(env.wake().await, [PollOutcome::Unchanged]);
    assert!(env.only().await.watch.is_waiting());
    let lookups = env.lookups();
    assert_eq!(lookups.len(), 1, "{lookups:?}");
    for (name, value) in [("state", "open"), ("head", HEAD), ("base", "release")] {
        assert_eq!(
            query_value(&lookups[0], name).as_deref(),
            Some(value),
            "{name}"
        );
    }

    env.mock.world().open_by_head.clear();
    env.open_pull(7, "release");
    env.advance(due());
    assert_eq!(env.wake().await, [PollOutcome::Delivered]);
    assert_eq!(env.only().await.watch.number, Some(7));
}

#[tokio::test]
async fn a_lookup_without_base_sends_none() {
    let env = Env::start().await;
    let session = env.session().await;
    env.wait_for_branch(&session, None).await;
    env.wake().await;
    let lookups = env.lookups();
    assert_eq!(lookups.len(), 1, "{lookups:?}");
    assert_eq!(query_value(&lookups[0], "state").as_deref(), Some("open"));
    assert_eq!(query_value(&lookups[0], "head").as_deref(), Some(HEAD));
    assert_eq!(query_value(&lookups[0], "base"), None);
}

/// Real delivery that appends, then fails as if the poller crashed right after.
struct CrashesAfterAppend {
    inner: SessionDelivery,
}

#[async_trait]
impl BatchDelivery for CrashesAfterAppend {
    fn jetstream(&self) -> &async_nats::jetstream::Context {
        self.inner.jetstream()
    }

    async fn deliver_text(
        &self,
        target: &DeliveryTarget,
        id: &str,
        text: &str,
    ) -> anyhow::Result<DeliveryOutcome> {
        self.inner.deliver_text(target, id, text).await?;
        anyhow::bail!("poller crashed after the append")
    }
}

#[tokio::test]
async fn an_opening_appended_before_a_crash_is_delivered_once() {
    let env = Env::start().await;
    let session = env.session().await;
    let waiting = env.wait_for_branch(&session, None).await;
    env.comment(1, "first look");
    env.open_pull(7, "main");
    let crashing = env.poller_with(Arc::new(CrashesAfterAppend {
        inner: env.delivery(),
    }));
    assert_eq!(outcomes(&crashing).await, [PollOutcome::DeliveryPending]);
    let bound = env.only().await.watch;
    assert_eq!(bound.number, Some(7));
    assert_eq!(bound.pending.as_ref().map(|p| p.batch_seq), Some(0));

    let mut notify = env.subscribe_notify().await;
    assert_eq!(env.wake().await, [PollOutcome::Delivered]);
    assert!(
        notified(&mut notify).await,
        "recovery activates the session"
    );
    let prompts = env.prompts(&session).await;
    assert_eq!(prompts.len(), 1, "{prompts:?}");
    assert_eq!(prompts[0].0, admission(&waiting.watch, 0));
    assert!(prompts[0].1.starts_with(&opened(", 1 event so far")));
    let watch = env.only().await.watch;
    assert!(watch.pending.is_none());
    assert_eq!(watch.batch_seq, 1);
}

#[tokio::test]
async fn a_waiting_watch_on_a_pull_request_the_session_already_watches_ends_quietly() {
    let env = Env::start().await;
    let session = env.session().await;
    env.watch(&session).await;
    let numbered = env.only().await.watch.key();
    env.wait_for_branch(&session, None).await;
    env.open_pull(7, "main");
    let mut polled = env.wake().await;
    polled.sort_by_key(|outcome| outcome.label());
    assert_eq!(polled, [PollOutcome::NotDue, PollOutcome::Superseded]);
    assert_eq!(env.only().await.watch.key(), numbered);
    assert!(env.prompts(&session).await.is_empty());
}

#[tokio::test]
async fn an_expired_watch_on_the_same_pull_request_does_not_suppress_the_opening() {
    let env = Env::start().await;
    let session = env.session().await;
    env.watch(&session).await;
    env.advance(env.settings.ttl + Duration::minutes(1));
    let waiting = env.wait_for_branch(&session, None).await;
    env.open_pull(7, "main");
    // Poll only the waiting watch, so the expired one is still stored meanwhile.
    assert_eq!(
        env.poller.poll_one(waiting).await.unwrap(),
        PollOutcome::Delivered
    );
    assert_eq!(env.stored().await.len(), 2);
    let prompts = env.prompts(&session).await;
    assert_eq!(prompts.len(), 1, "{prompts:?}");
    assert!(prompts[0].1.starts_with(&opened("")), "{}", prompts[0].1);
}
