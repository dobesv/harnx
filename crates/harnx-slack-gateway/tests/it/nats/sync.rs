// SPDX-License-Identifier: MIT OR Apache-2.0

//! Sessions that Slack threads follow. A real worker runs them, with a model that waits for the
//! test before it says something.

mod failures;
pub mod handoff;
mod layout;
mod limits;
pub mod model;
mod notices;
mod rows;
mod sessions;
mod sign;
mod start;
pub mod support;
mod sweep;
mod takeover;
pub mod tools;

use super::{
    inbox::support::until,
    prompt::support::{first, thread},
};
use crate::fake_slack::FakeAnswer;
use harnx_core::{message::MessageRole, session::SessionLogEntry};
use harnx_slack_gateway::records::ThreadRecord;
use model::Answer;
use support::{answered, World};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reply_streams_into_the_thread_once() {
    let Some(world) = World::start().await else {
        return;
    };
    let model = &world.model;
    model.plan(Answer::live(&["Hello ", "big ", "world"]));
    let _replica = world.replica().await;
    world.pass_on(&first("hello")).await;
    let key = world.session().await.storage_key;
    world.wait_for_follower(&key).await;
    for shown in ["Hello ", "Hello big ", "Hello big world"] {
        model.go();
        world.wait_for_answers(&[shown]).await;
    }
    model.go();
    world.wait_until_done().await;

    world.wait_for_answers(&["Hello big world"]).await;
    assert_eq!(world.slack.calls("chat.startStream").len(), 1);
    assert_eq!(world.slack.calls("chat.stopStream").len(), 1);
    assert_eq!(world.statuses().last().unwrap(), "active");
    let [record] = world.sync_records().await.try_into().unwrap();
    assert!(record.message.is_none() && record.passage.is_empty());
    let (last, _) = world.log(&key).last_entry_async().await.unwrap().unwrap();
    assert_eq!(record.position.entry, last);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prompt_from_another_client_is_shown_and_answered_in_the_thread() {
    let Some(world) = World::start().await else {
        return;
    };
    let _replica = world.replica().await;
    world.pass_on(&first("hello")).await;
    world.wait_for_answers(&["Done."]).await;
    world.wait_until_done().await;

    world.model.plan(Answer::live(&["Hello", " again"]));
    let session = world.session().await;
    world.show_prompt(&session, "are you there?").await;
    for _ in 0..3 {
        world.model.go();
    }
    let reply = answered("are you there?", "Hello again");
    world.wait_for_answers(&["Done.", &reply]).await;
}

/// What the record says was sent is always in the thread, also while Slack refuses the text.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_append_does_not_advance_the_position() {
    let Some(world) = World::start().await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    world
        .model
        .plan(Answer::live(&["Hello "]).with_full("Hello big world"));
    let _replica = world.replica().await;
    world.show_prompt(&session, "go").await;
    let whole = answered("go", "Hello big world");
    world.model.go();
    world.wait_for_saved_passage("Hello ").await;
    for _ in 0..6 {
        let answer = FakeAnswer::Status(503);
        world.slack.fail_next("chat.appendStream", answer);
    }
    world.model.go();
    until("the text arrives", async || {
        let [record] = world.sync_records().await.try_into().unwrap();
        let position = record.position.entry;
        let is_past_the_reply = world.has_reply_by(&session, position).await;
        let shown = world.answers().concat();
        assert!(shown.contains(&record.passage), "{record:?}");
        assert!(!is_past_the_reply || shown == whole, "{record:?}");
        shown == whole
    })
    .await;
    world.wait_until_done().await;
    world.wait_for_answers(&[&whole]).await;
}

impl World {
    /// Whether one of the session's first `position` entries is an answer of the model.
    async fn has_reply_by(&self, session: &ThreadRecord, position: u64) -> bool {
        let log = self.log(&session.storage_key);
        let entries = log.load_events_latest_async().await.unwrap();
        entries.iter().any(|(number, entry)| {
            let role = MessageRole::Assistant;
            let is_reply =
                matches!(entry, SessionLogEntry::Message { role: by, .. } if *by == role);
            is_reply && *number <= position
        })
    }
}

/// A failure of one thread's Slack calls doesn't make the session's other thread do anything
/// again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_failing_thread_is_tried_again() {
    let Some(world) = World::start().await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let other = support::another_thread(1);
    world.follow(&session, other.clone()).await;
    let replica = world.replica().await;
    world.prompt(&session, "go").await;
    let reply = answered("go", "Done.");
    world.wait_for_answers(&[&reply]).await;
    world.wait_for_text_of(&other, &[&reply]).await;
    world.wait_until_done().await;
    replica.stop().await;

    let statuses_of = |ts: &str| {
        let calls = world.slack.calls("agents.sessions.setStatus");
        calls.iter().filter(|call| call["thread_ts"] == ts).count()
    };
    let before = (statuses_of(&thread().ts), statuses_of(&other.ts));
    // This record can be read, but no log has such a position.
    let records = world.sync_records().await;
    let broken = records
        .iter()
        .find(|record| record.thread == Some(other.clone()));
    let broken = broken.unwrap().clone();
    let mut unusable = broken.clone();
    unusable.position.log = None;
    world.records.put_sync(&broken, &unusable).await.unwrap();
    let _replica = world.replica().await;
    world.notify(&session.storage_key).await;
    until("the good thread is done", async || {
        statuses_of(&thread().ts) > before.0
    })
    .await;
    // Long enough for several more tries.
    tokio::time::sleep(std::time::Duration::from_secs(4)).await;
    assert_eq!(statuses_of(&thread().ts), before.0 + 1);
    assert_eq!(statuses_of(&other.ts), before.1);
    assert_eq!(world.open_notices().await, 1);

    world.records.put_sync(&unusable, &broken).await.unwrap();
    world.wait_until_done().await;
    assert_eq!(statuses_of(&thread().ts), before.0 + 1);
    assert_eq!(statuses_of(&other.ts), before.1 + 1);
}
