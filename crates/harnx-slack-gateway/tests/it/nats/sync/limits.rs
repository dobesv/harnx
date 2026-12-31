// SPDX-License-Identifier: MIT OR Apache-2.0

//! How many threads a replica follows, and for how long.

use super::{
    super::inbox::support::until,
    model::Answer,
    support::{another_thread, answered, quick, quoted, World},
};
use harnx_slack_gateway::{records::ThreadRecord, sync::SyncTimings};
use std::time::Duration;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_more_than_max_threads_at_once() {
    let Some(world) = World::start().await else {
        return;
    };
    let mut sessions = Vec::new();
    for number in 0..4 {
        let thread = another_thread(number);
        let id = format!("session-{number}");
        let session = world.session_for(thread.clone(), "helper", &id).await;
        world.model.plan(Answer::live(&["Hello"]));
        world.prompt(&session, "go").await;
        sessions.push((thread, session));
    }
    until("every model call runs", async || world.model.calls() == 4).await;
    let _replica = world.replica_with(quick(), 2).await;
    let followed = async || {
        let mut count = 0;
        for (_, session) in &sessions {
            count += usize::from(world.is_followed(&session.storage_key).await);
        }
        count
    };
    until("both places are taken", async || followed().await == 2).await;
    for _ in 0..10 {
        assert_eq!(followed().await, 2);
    }
    for _ in 0..8 {
        world.model.go();
    }
    let reply = answered("go", "Hello");
    for (thread, _) in &sessions {
        world.wait_for_text_of(thread, &[&reply]).await;
    }
}

/// Each of a session's threads takes a place.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn threads_of_one_session_take_a_place_each() {
    let Some(world) = World::start().await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let threads = [1, 2].map(another_thread);
    for thread in &threads {
        world.follow(&session, thread.clone()).await;
    }
    world.model.plan(Answer::live(&["Hello"]));
    world.prompt(&session, "go").await;
    let _replica = world.replica_with(quick(), 2).await;
    let prompts = || {
        let started = world.slack.calls("chat.startStream");
        started.len()
    };
    until("two threads show the prompt", async || prompts() == 2).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(prompts(), 2);
    world.model.go();
    world.model.go();
    let reply = answered("go", "Hello");
    world.wait_for_answers(&[&reply]).await;
    for thread in &threads {
        world.wait_for_text_of(thread, &[&reply]).await;
    }
    world.wait_until_done().await;
}

/// A replica keeps a passage it has begun, and gives the thread away after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_long_followed_session_is_handed_over_between_passages() {
    let Some(world) = World::start().await else {
        return;
    };
    let timings = SyncTimings {
        longest_follow: Duration::from_secs(3),
        ..quick()
    };
    let session = world.followed_session("helper", "session-1").await;
    world.model.plan(Answer::live(&["Hello", " world"]));
    let _replica = world.replica_with(timings, 50).await;
    world.show_prompt(&session, "go").await;
    world.model.go();
    world.wait_for_saved_passage("Hello").await;
    let notices = world.newest_notice(&session).await;
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(world.newest_notice(&session).await, notices);
    world.model.plan(Answer::live(&["Next"]));
    world.prompt(&session, "more").await;
    world.model.go();
    world.model.go();
    until("the replica sends itself a notice", async || {
        world.newest_notice(&session).await > notices
    })
    .await;
    world.model.go();
    world.model.go();
    let text = format!("{}\n\nHello world\n\n{}", quoted("go"), quoted("more"));
    world.wait_for_answers(&[&text, "Next"]).await;
}

/// Nothing comes any more, so the passage never ends. Another replica may have more luck.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_endless_passage_is_handed_over_too() {
    let Some(world) = World::start().await else {
        return;
    };
    let timings = SyncTimings {
        longest_follow: Duration::from_secs(1),
        ..quick()
    };
    let session = world.followed_session("helper", "session-1").await;
    world.model.plan(Answer::live(&["Hello", " world"]));
    let _replica = world.replica_with(timings, 50).await;
    world.show_prompt(&session, "go").await;
    world.model.go();
    world.wait_for_saved_passage("Hello").await;
    let notices = world.newest_notice(&session).await;
    until("the replica sends itself a notice", async || {
        world.newest_notice(&session).await > notices
    })
    .await;
    assert_eq!(world.slack.calls("chat.stopStream").len(), 0);
    world.model.go();
    world.model.go();
    let text = answered("go", "Hello world");
    world.wait_for_answers(&[&text]).await;
}

impl World {
    /// Grows with each notice about the session.
    async fn newest_notice(&self, session: &ThreadRecord) -> u64 {
        let stream = harnx_runtime::session_notices::STREAM;
        let stream = self.harnx.js.get_stream(stream).await.unwrap();
        let subject = format!("harnx.session_notices.slack.{}", session.storage_key);
        let notice = stream.get_last_raw_message_by_subject(&subject).await;
        notice.unwrap().sequence
    }
}
