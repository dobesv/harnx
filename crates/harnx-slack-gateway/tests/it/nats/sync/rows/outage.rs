// SPDX-License-Identifier: MIT OR Apache-2.0

//! What Slack doesn't take of the rows never costs or delays text.

use super::*;
use crate::{fake_slack::FakeAnswer, nats::sync::support::quick};
use harnx_slack_gateway::{reply::Timings, sync::SyncTimings};
use std::time::Duration;

/// Slack starts no messages for a while, and text is posted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn text_that_was_posted_is_not_sent_again_for_its_rows() {
    let Some(world) = World::with_tools(HELPER, "").await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    world.slack.break_down("chat.startStream");
    let replica = world.replica().await;
    world.model.plan(slow("I look.", "dishes"));
    world.prompt(&session, "go").await;
    world.tools.wait_for(1).await;
    world.wait_for_answers(&[&quoted("go"), "I look."]).await;
    world.tools.go();
    let texts = [&quoted("go"), "I look.", "Done."];
    world.wait_for_answers(&texts).await;
    world.wait_for_turn(&session, 1).await;
    until("the text is done with", async || {
        let (last, _) = world
            .log(&session.storage_key)
            .last_entry_async()
            .await
            .unwrap()
            .unwrap();
        world.record().await.position.entry == last
    })
    .await;
    // Only one replica reads the record from here on.
    replica.stop().await;
    assert_eq!(world.answers(), texts);
    assert!(!world.record().await.rows.is_empty());

    world.slack.stop_failing();
    let _next = world.replica().await;
    world.notify(&session.storage_key).await;
    world.wait_for_rows(&[slow_row(DONE)]).await;
    world.wait_until_done().await;
    assert_eq!(world.slack.calls("chat.postMessage").len(), 3);
    assert_eq!(world.answers(), [&texts[..], &[""]].concat());
    assert!(world.record().await.rows.is_empty());
}

/// Slack has a problem with every call that has rows. Trying one again and again takes a minute.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn text_does_not_wait_for_rows() {
    let Some(world) = World::with_tools(HELPER, "").await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    world.slack.fail_rows(FakeAnswer::Status(503));
    let timings = SyncTimings {
        reply: Timings {
            retry_time: Duration::from_secs(60),
            ..quick().reply
        },
        ..quick()
    };
    let _replica = world.replica_with(timings, 50).await;
    for what in ["dishes", "floor"] {
        world.model.plan(slow("I look.", what));
    }
    world.tools.go();
    world.tools.go();
    let text = answered("go", "I look.\n\nI look.\n\nDone.");
    let answering = async {
        world.prompt(&session, "go").await;
        world.wait_for_answers(&[&text]).await;
    };
    let in_time = tokio::time::timeout(Duration::from_secs(20), answering).await;
    in_time.expect("the text waits for the rows");
    world.wait_for_turn(&session, 1).await;
    assert_eq!(world.open_notices().await, 1, "the rows are tried again");

    world.slack.stop_failing();
    let mut second = row(SLOW, DONE, "Slowly: floor");
    second.id = "tool:2".into();
    world.wait_for_rows(&[slow_row(DONE), second]).await;
    world.wait_until_done().await;
    assert_eq!(world.answers().concat(), text);
}

/// Then the rest of the reply has only text, and nobody tries the rows again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refused_rows_do_not_stay_in_the_record() {
    let Some(world) = World::with_tools(HELPER, "").await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    world.slack.fail_rows(FakeAnswer::Code("invalid_chunks"));
    let _replica = world.replica().await;
    world.model.plan(slow("I look.", "dishes"));
    world.tools.go();
    world.prompt(&session, "go").await;
    let text = answered("go", "I look.\n\nDone.");
    world.wait_for_answers(&[&text]).await;
    world.wait_until_done().await;
    assert_eq!(world.rows(), [[]]);
    let refused = json!(world.slack.calls("chat.appendStream")).to_string();
    assert_eq!(refused.matches("\"task_update\"").count(), 1);
    let record = world.record().await;
    assert!(record.rows.is_empty() && record.message.is_none());
}

/// The end of the turn waits to try the row again, here for an hour. A stop doesn't wait for that.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_ends_the_wait_for_a_row() {
    let Some(world) = World::with_tools(HELPER, "").await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let timings = SyncTimings {
        reply: Timings {
            first_retry: Duration::from_secs(3_600),
            ..quick().reply
        },
        ..quick()
    };
    let replica = world.replica_with(timings, 50).await;
    world.model.plan(slow("I look.", "dishes"));
    world.prompt(&session, "go").await;
    world.wait_for_rows(&[slow_row(RUNNING)]).await;
    world.wait_for_saved_row("Slowly: dishes").await;
    world.slack.fail_rows(FakeAnswer::Status(503));
    world.tools.go();
    let text = answered("go", "I look.\n\nDone.");
    world.wait_for_answers(&[&text]).await;
    world.wait_for_turn(&session, 1).await;
    replica.stop().await;
    assert_eq!(world.slack.calls("chat.stopStream").len(), 0);

    world.slack.stop_failing();
    let _next = world.replica().await;
    world.notify(&session.storage_key).await;
    world.wait_until_done().await;
    assert_eq!(world.rows(), [[slow_row(DONE)]]);
    assert_eq!(world.answers(), [text]);
}
