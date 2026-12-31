// SPDX-License-Identifier: MIT OR Apache-2.0

//! Slack's sign that an agent works, when Slack doesn't take it. A sign that nobody ends stays on
//! for an hour.

use super::{
    super::prompt::support::{first, Gateway},
    model::Answer,
    support::{answered, World},
};
use crate::fake_slack::FakeAnswer;
use std::time::Duration;
use tokio::time::Instant;

const METHOD: &str = "agents.sessions.setStatus";
/// Well below the 15 s that a call to Slack may take.
const NOT_LONG: Duration = Duration::from_secs(8);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_sign_ends_after_some_failures() {
    let Some(world) = World::start().await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let failures = [
        FakeAnswer::Status(503),
        FakeAnswer::RateLimited(1),
        FakeAnswer::Hang,
    ];
    for failure in failures {
        world.slack.fail_next(METHOD, failure);
    }
    // Over before anyone follows it, so that nobody sets the sign.
    world.prompt(&session, "go").await;
    world.wait_for_turn(&session, 1).await;
    world.follow_once().await.0.unwrap();
    assert_eq!(world.answers(), [answered("go", "Done.")]);
    assert_eq!(world.statuses(), ["active"; 4]);
}

/// The thread has a place that others may need.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nobody_waits_long_to_end_the_sign() {
    let Some(world) = World::start().await else {
        return;
    };
    world.followed_session("helper", "session-1").await;
    for failure in [FakeAnswer::RateLimited(3600), FakeAnswer::Code("a_code")] {
        world.slack.fail_next(METHOD, failure);
        let begun = Instant::now();
        world.follow_once().await.0.unwrap();
        assert!(begun.elapsed() < NOT_LONG, "{:?}", begun.elapsed());
    }
    assert_eq!(world.statuses(), ["active"; 2]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn text_does_not_wait_for_the_sign() {
    let Some(world) = World::start().await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    world.model.plan(Answer::live(&["Hello"]));
    let _replica = world.replica().await;
    world.show_prompt(&session, "go").await;
    world.slack.fail_next(METHOD, FakeAnswer::Hang);
    world.model.go();
    let begun = Instant::now();
    world.wait_for_answers(&[&answered("go", "Hello")]).await;
    assert!(begun.elapsed() < NOT_LONG, "{:?}", begun.elapsed());
    assert_eq!(world.statuses(), ["processing"]);
    world.model.go();
}

#[tokio::test]
async fn a_prompt_does_not_wait_for_the_sign() {
    let Some(gateway) = Gateway::start().await else {
        return;
    };
    gateway.slack.fail_next(METHOD, FakeAnswer::Hang);
    let begun = Instant::now();
    gateway.pass_on(&first("hello")).await;
    assert!(begun.elapsed() < NOT_LONG, "{:?}", begun.elapsed());
}
