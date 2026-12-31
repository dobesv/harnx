// SPDX-License-Identifier: MIT OR Apache-2.0

//! Notices that are missing, or lead to nothing.

use super::{
    super::{
        inbox::support::{until, Log},
        prompt::support::{first, reply, thread},
    },
    model::Answer,
    support::{answered, assert_not_logged, quick, World},
};
use crate::fake_slack::FakeAnswer;
use futures_util::StreamExt;
use harnx_runtime::{nats_session_metadata::session_listeners, session_notices::STREAM};
use harnx_slack_gateway::{
    prompt::LISTENER,
    records::{SyncRecord, ThreadRecord},
    sweep::{run_sweep, sweep},
    sync::{SweepTimings, SyncTimings},
};
use std::{sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;

impl World {
    pub async fn listens(&self, session: &ThreadRecord) -> bool {
        let metadata = self.metadata(&session.storage_key).await.unwrap();
        session_listeners(&metadata).unwrap().contains(LISTENER)
    }

    /// Run a turn that nobody is told of.
    async fn run_unnoticed_turn(&self, session: &ThreadRecord) {
        let metadata = &self.harnx.metadata;
        let removing = metadata.remove_session_listener(&session.storage_key, LISTENER);
        removing.await.unwrap();
        self.prompt(session, "go").await;
        until("the turn ran", async || self.model.finished() == 1).await;
    }

    pub async fn notices_sent(&self) -> u64 {
        let stream = self.harnx.js.get_stream(STREAM).await;
        stream.map_or(0, |stream| stream.cached_info().state.last_sequence)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missed_notice_is_repaired_by_the_sweep() {
    let Some(world) = World::start().await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let _replica = world.replica().await;
    world.run_unnoticed_turn(&session).await;
    assert_eq!(world.answers(), [""; 0]);
    assert_eq!(world.notices_sent().await, 0);

    let deps = world.deps(quick()).await;
    assert_eq!(sweep(&deps).await.unwrap(), 1);
    let text = answered("go", "Done.");
    world.wait_for_answers(&[&text]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_replica_sweeps_until_it_stops() {
    let Some(world) = World::start().await else {
        return;
    };
    world.followed_session("helper", "session-1").await;
    let timings = SyncTimings {
        sweep: SweepTimings {
            interval: Duration::from_secs(2),
            ..Default::default()
        },
        ..quick()
    };
    let start = async || {
        let stop = CancellationToken::new();
        let deps = Arc::new(world.deps(timings.clone()).await);
        (tokio::spawn(run_sweep(deps, stop.clone())), stop)
    };
    let (first, stop_first) = start().await;
    until("it sweeps", async || world.notices_sent().await == 1).await;
    let (second, stop_second) = start().await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(world.notices_sent().await, 1);
    until("it sweeps again", async || world.notices_sent().await == 2).await;
    stop_first.cancel();
    first.await.unwrap().unwrap();
    until("the other one does", async || {
        world.notices_sent().await == 3
    })
    .await;
    stop_second.cancel();
    second.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_that_no_thread_follows_stops_sending_notices() {
    let Some(world) = World::start().await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let [record] = world.sync_records().await.try_into().unwrap();
    world.records.forget_sync(&record).await.unwrap();
    let _replica = world.replica().await;
    world.notify(&session.storage_key).await;
    world.wait_until_done().await;
    assert!(!world.listens(&session).await);
}

/// What asks for the threads that follow a session.
const LIST: &str = "$JS.API.STREAM.INFO.KV_harnx_slack";
const HELD: &str = "harnx.test.held_lists";
const PASSED_ON: &str = "harnx.test.passed_on_lists";

/// A message ties a thread to the session after the replica found none, and before it removes the
/// listener. The test gets each question for the threads and passes it on when it likes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_thread_that_comes_while_the_listener_goes_is_followed() {
    let config = format!("mappings: {{ \"{LIST}\": \"{HELD}\", \"{PASSED_ON}\": \"{LIST}\" }}");
    let (ask, mut questions) = tokio::sync::mpsc::unbounded_channel();
    let mut client = None;
    let relay = async |relay: async_nats::Client| {
        let mut held = relay.subscribe(HELD).await.unwrap();
        relay.flush().await.unwrap();
        client = Some(relay.clone());
        tokio::spawn(async move {
            while let Some(question) = held.next().await {
                let lists_threads = String::from_utf8_lossy(&question.payload).contains(".sync.");
                if lists_threads {
                    ask.send(question).unwrap();
                } else {
                    pass_on(&relay, question).await;
                }
            }
        });
    };
    let Some(world) = World::with_relay(config, relay).await else {
        return;
    };
    let client = client.unwrap();
    let session = world.followed_session("helper", "session-1").await;
    // Nothing is listed so far, so this is the first question.
    let record = SyncRecord {
        thread: Some(thread()),
        user: "U1".into(),
        team: "T1".into(),
        agent: "helper".into(),
        session_id: "session-1".into(),
        ..Default::default()
    };
    world.records.forget_sync(&record).await.unwrap();
    let _replica = world.replica().await;
    world.notify(&session.storage_key).await;
    let first = questions.recv().await.unwrap();
    pass_on(&client, first).await;
    let second = questions.recv().await.unwrap();
    assert!(!world.listens(&session).await);
    world.records.add_sync(&record).await.unwrap();
    pass_on(&client, second).await;
    until("the listener is back", async || {
        world.listens(&session).await
    })
    .await;

    tokio::spawn(async move {
        while let Some(question) = questions.recv().await {
            pass_on(&client, question).await;
        }
    });
    world.prompt(&session, "go").await;
    let text = answered("go", "Done.");
    world.wait_for_answers(&[&text]).await;
}

async fn pass_on(client: &async_nats::Client, question: async_nats::Message) {
    let asked = client.publish_with_reply(PASSED_ON, question.reply.unwrap(), question.payload);
    asked.await.unwrap();
}

/// After `ThreadGone` the thread is forgotten, and a DM that comes anyway brings it back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_thread_that_is_gone_is_forgotten() {
    let Some(world) = World::start().await else {
        return;
    };
    let logged = Log::install();
    let gone = FakeAnswer::Code("channel_not_found");
    world.slack.fail_next("chat.startStream", gone);
    world.model.plan(Answer::whole("Secret answer"));
    world.pass_on(&first("secret question")).await;
    let session = world.gateway.session().await;
    let _replica = world.replica().await;
    until("the record is gone", async || {
        world.sync_records().await.is_empty()
    })
    .await;
    world.wait_until_done().await;
    assert_eq!(world.answers(), [""; 0]);

    world.pass_on(&reply("are you there?")).await;
    world.wait_for_answers(&["Done."]).await;
    assert!(world.listens(&session).await);
    assert_not_logged(&logged, &["ecret answer", "ecret question"]);
    let logged = logged.text();
    assert!(logged.contains("DEBUG following "), "{logged}");
    assert!(logged.contains(": ThreadGone"), "{logged}");
}

/// Slack refuses everything for a while.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_reply_is_tried_again_later() {
    let Some(world) = World::start().await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    for _ in 0..3 {
        for method in ["chat.startStream", "chat.postMessage"] {
            let revoked = FakeAnswer::Code("token_revoked");
            world.slack.fail_next(method, revoked);
        }
    }
    let _replica = world.replica().await;
    world.prompt(&session, "go").await;
    let text = answered("go", "Done.");
    world.wait_for_answers(&[&text]).await;
    assert_eq!(world.slack.calls("chat.startStream").len(), 4);
    assert_eq!(world.slack.thread_text(&thread()).len(), 1);
}

/// While one notice is followed, NATS brings up the other again and again, because the thread is
/// busy. Those are no failures.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_first_failure_is_tried_again_soon() {
    let Some(world) = World::start().await else {
        return;
    };
    let timings = SyncTimings {
        first_retry: Duration::from_secs(1),
        longest_retry: Duration::from_secs(20),
        ..quick()
    };
    let session = world.followed_session("helper", "session-1").await;
    world.model.plan(Answer::live(&["Hello ", "world"]));
    let _replica = world.replica_with(timings, 50).await;
    world.show_prompt(&session, "go").await;
    world.model.go();
    world.wait_for_saved_passage("Hello ").await;
    world.notify(&session.storage_key).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    // Too long to wait for. One for each notice.
    for _ in 0..2 {
        let refused = FakeAnswer::RateLimited(3600);
        world.slack.fail_next("chat.appendStream", refused);
    }
    for _ in 0..2 {
        world.model.go();
    }
    let failed = tokio::time::Instant::now();
    world
        .wait_for_answers(&[&answered("go", "Hello world")])
        .await;
    assert!(world.slack.calls("chat.appendStream").len() >= 3);
    assert!(failed.elapsed() < Duration::from_secs(8));
}

/// Slack took text again since the earlier failures, so they say nothing about this one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failure_after_a_recovery_is_tried_again_soon() {
    let Some(world) = World::start().await else {
        return;
    };
    let timings = SyncTimings {
        first_retry: Duration::from_millis(500),
        longest_retry: Duration::from_secs(20),
        ..quick()
    };
    let session = world.followed_session("helper", "session-1").await;
    for _ in 0..4 {
        for method in ["chat.startStream", "chat.postMessage"] {
            let revoked = FakeAnswer::Code("token_revoked");
            world.slack.fail_next(method, revoked);
        }
    }
    world.model.plan(Answer::live(&["Hello ", "world"]));
    let _replica = world.replica_with(timings, 50).await;
    world.show_prompt(&session, "go").await;
    assert_eq!(world.slack.calls("chat.startStream").len(), 5);

    // Following goes on from here, until this fails.
    let refused = FakeAnswer::RateLimited(3600);
    world.slack.fail_next("chat.appendStream", refused);
    world.model.go();
    let is_refused = async || world.slack.calls("chat.appendStream").len() == 1;
    until("Slack refuses the text", is_refused).await;
    let failed = tokio::time::Instant::now();
    for _ in 0..2 {
        world.model.go();
    }
    world
        .wait_for_answers(&[&answered("go", "Hello world")])
        .await;
    // As a fifth failure in a row it would wait for 8 s.
    assert!(failed.elapsed() < Duration::from_secs(5));
}

/// When a worker is slow to take a prompt, the thread is found idle before the turn begins, and
/// the sign ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_running_turn_sets_the_sign_once() {
    let Some(world) = World::start().await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let _replica = world.replica().await;
    for turn in 1..=2 {
        world.model.plan(Answer::live(&["Hello ", "big ", "world"]));
        world.show_prompt(&session, "go").await;
        world.model.go();
        until("the sign is set", async || {
            world.times_set("processing") == turn
        })
        .await;
        for _ in 0..3 {
            world.model.go();
        }
        world.wait_until_done().await;
        assert_eq!(world.times_set("processing"), turn);
        assert_eq!(world.statuses().last().unwrap(), "active");
    }
}

/// Something went wrong between removing the listener and adding it again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_thread_without_a_listener_gets_it_back() {
    let Some(world) = World::start().await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let metadata = &world.harnx.metadata;
    let removing = metadata.remove_session_listener(&session.storage_key, LISTENER);
    removing.await.unwrap();
    let _replica = world.replica().await;
    world.notify(&session.storage_key).await;
    world.wait_until_done().await;
    assert!(world.listens(&session).await);

    let revision = async || {
        let record = metadata.get(&session.storage_key).await.unwrap();
        record.unwrap().revision
    };
    let before = revision().await;
    world.notify(&session.storage_key).await;
    world.wait_until_done().await;
    assert_eq!(revision().await, before);
}
