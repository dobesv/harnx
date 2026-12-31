// SPDX-License-Identifier: MIT OR Apache-2.0

//! When a failure counts as the first one again, after which the next try comes soon.

use super::{
    super::inbox::support::until,
    model::Answer,
    support::{answered, quick, quoted, World},
};
use crate::fake_slack::FakeAnswer;
use harnx_slack_gateway::sync::{sync_thread, SyncEnd, SyncTimings};
use std::{
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

impl World {
    /// Follow the session for its thread. Returns how that ended, and how often it said that the
    /// thread had got on.
    pub async fn follow_once(&self) -> (anyhow::Result<SyncEnd>, usize) {
        let [record] = self.sync_records().await.try_into().unwrap();
        let deps = self.deps(quick()).await;
        let count = AtomicUsize::new(0);
        let got_on = || {
            count.fetch_add(1, Ordering::SeqCst);
        };
        let stop = CancellationToken::new();
        let end = sync_thread(&deps, record, &stop, &got_on).await;
        (end, count.into_inner())
    }
}

/// Every try posts the text again, because nobody knows that Slack has it. So the tries must get
/// rarer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tries_get_rarer_while_nothing_can_be_saved() {
    // What saves how far a thread is.
    let saves = World::with_refusals("$KV.harnx_slack.sync", 3).await;
    let Some((world, refusals)) = saves else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let timings = SyncTimings {
        first_retry: Duration::from_millis(500),
        longest_retry: Duration::from_secs(20),
        ..quick()
    };
    refusals.switch(true);
    let _replica = world.replica_with(timings, 50).await;
    world.prompt(&session, "go").await;
    let is_tried = async |count| {
        let tried = async || world.slack.calls("chat.startStream").len() >= count;
        until("the text is sent again", tried).await;
        Instant::now()
    };
    let first = is_tried(1).await;
    let fifth = is_tried(5).await;
    assert!(world.answers().iter().all(|text| *text == quoted("go")));
    // The waits are 0.5 s, 1 s, 2 s and 4 s.
    let took = fifth - first;
    assert!(took >= Duration::from_secs(7), "{took:?}");

    refusals.switch(false);
    world.wait_until_done().await;
    assert_eq!(world.answers().last().unwrap(), &answered("go", "Done."));
}

/// Slack takes the first part of a text and refuses the rest.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_part_that_is_saved_after_a_failure_counts() {
    let Some(world) = World::start().await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    // More than one message takes.
    let text = "one more paragraph\n\n".repeat(600);
    world.model.plan(Answer::live(&[&text]));
    world.prompt(&session, "go").await;
    until("the turn runs", async || world.model.calls() == 1).await;
    let model = async {
        let prompt = quoted("go");
        world.wait_for_answers(&[&prompt]).await;
        for method in ["chat.startStream", "chat.postMessage"] {
            let revoked = FakeAnswer::Code("token_revoked");
            world.slack.fail_next(method, revoked);
        }
        world.model.go();
    };
    let ((end, got_on), ()) = tokio::join!(world.follow_once(), model);
    assert!(end.is_err(), "{end:?}");
    let [record] = world.sync_records().await.try_into().unwrap();
    let saved = record.passage.len();
    assert!(
        saved > 0 && saved < text.len(),
        "{saved} of {}: {end:?}",
        text.len()
    );
    // For the prompt, and for the part.
    assert_eq!(got_on, 2);
    world.model.go();
}

/// The text goes nowhere then, so it says nothing about whether Slack works.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn text_that_is_dropped_does_not_count() {
    let Some(world) = World::start().await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    world.prompt(&session, "go").await;
    world.wait_for_turn(&session, 1).await;
    let stopped = FakeAnswer::Code("stopped_by_user");
    world.slack.fail_next("chat.appendStream", stopped);
    let (end, got_on) = world.follow_once().await;
    assert_eq!(end.unwrap(), SyncEnd::Idle);
    assert_eq!(world.slack.calls("chat.appendStream").len(), 1);
    assert_eq!(world.answers(), [quoted("go")]);
    // For the prompt only.
    assert_eq!(got_on, 1);
}
