// SPDX-License-Identifier: MIT OR Apache-2.0

//! Several replicas, some of which die, stop or lose a thread.

use super::{
    super::inbox::support::until,
    model::Answer,
    support::{answered, quick, World},
};
use crate::{fake_slack::FakeAnswer, nats::prompt::support::thread};
use async_nats::jetstream::kv;
use futures_util::TryStreamExt;
use harnx_core::session::SessionLogEntry;
use harnx_slack_gateway::sync::{sync_thread, SyncEnd};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// A reply to the prompt `go`.
fn reply(text: &str) -> String {
    answered("go", text)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_replicas_never_write_one_thread_at_the_same_time() {
    let Some(world) = World::start().await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let (_first, _second) = (world.replica().await, world.replica().await);
    world.slack.slow_down(Duration::from_millis(30));
    let mut expected = String::new();
    for round in 0..3 {
        let pieces: Vec<String> = (0..8).map(|piece| format!("{round}.{piece} ")).collect();
        let pieces: Vec<&str> = pieces.iter().map(String::as_str).collect();
        world.model.plan(Answer::live(&pieces));
        world.show_prompt(&session, "go").await;
        for _ in 0..pieces.len() + 1 {
            // Both replicas get to look at the session again and again.
            world.notify(&session.storage_key).await;
            world.model.go();
            tokio::time::sleep(Duration::from_millis(60)).await;
        }
        expected += &reply(&pieces.concat());
        until("the reply is there", async || {
            assert_eq!(world.slack.overlapping_writes(), []);
            world.answers().concat() == expected
        })
        .await;
    }
    world.wait_until_done().await;
    assert_eq!(world.answers().concat(), expected);
    assert_eq!(world.slack.overlapping_writes(), []);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_replica_that_dies_mid_reply_is_replaced() {
    let Some(world) = World::start().await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let model = &world.model;
    model.plan(Answer::live(&["Hello ", "big ", "wide ", "world"]));
    let replica = world.replica().await;
    world.show_prompt(&session, "go").await;
    model.go();
    world.wait_for_saved_passage("Hello ").await;
    replica.kill();
    until("it is dead", async || {
        !world.is_followed(&session.storage_key).await
    })
    .await;
    model.go();

    let _next = world.replica().await;
    // NATS would bring the old notice again after 30 s. The worker's next one comes sooner.
    world.notify(&session.storage_key).await;
    world.wait_for_follower(&session.storage_key).await;
    for _ in 0..3 {
        model.go();
    }
    world
        .wait_for_answers(&[&reply("Hello big wide world")])
        .await;
    world.wait_until_done().await;
    world
        .wait_for_answers(&[&reply("Hello big wide world")])
        .await;
    assert_eq!(world.slack.calls("chat.startStream").len(), 1);
}

/// NATS brings back the notice of a dead replica by itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unanswered_notice_comes_back() {
    let Some(world) = World::start().await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    world.model.plan(Answer::live(&["Hello"]));
    let replica = world.replica().await;
    world.show_prompt(&session, "go").await;
    // Or the next replica repeats the prompt.
    until("the prompt is saved", async || {
        world.sync_records().await[0].message.is_some()
    })
    .await;
    replica.kill();
    let _next = world.replica().await;
    world.model.go();
    world.model.go();
    world.wait_for_answers(&[&reply("Hello")]).await;
}

/// Slack has the text, and the record doesn't say so yet.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_crash_before_the_save_repeats_only_the_last_piece() {
    let Some(world) = World::start().await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let model = &world.model;
    model.plan(Answer::live(&["Hello ", "big ", "world"]));
    let replica = world.replica().await;
    world.show_prompt(&session, "go").await;
    model.go();
    world.wait_for_saved_passage("Hello ").await;
    world.refuse_records().await;
    model.go();
    world.wait_for_answers(&[&reply("Hello big ")]).await;
    replica.kill();
    world.accept_records().await;

    let _next = world.replica().await;
    world.notify(&session.storage_key).await;
    model.go();
    model.go();
    world
        .wait_for_answers(&[&reply("Hello big big world")])
        .await;
    world.wait_until_done().await;
}

/// The replica dies while it waits for Slack, which never got the text.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_crash_during_a_call_loses_nothing() {
    let Some(world) = World::start().await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let model = &world.model;
    model.plan(Answer::live(&["Hello ", "big ", "world"]));
    let replica = world.replica().await;
    world.show_prompt(&session, "go").await;
    model.go();
    world.wait_for_saved_passage("Hello ").await;
    world.slack.fail_next("chat.appendStream", FakeAnswer::Hang);
    let calls = world.writes();
    model.go();
    until("Slack is called", async || world.writes() > calls).await;
    replica.kill();

    let _next = world.replica().await;
    world.notify(&session.storage_key).await;
    model.go();
    model.go();
    world.wait_for_answers(&[&reply("Hello big world")]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_mid_reply_hands_over_and_continues_the_same_message() {
    let Some(world) = World::start().await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let model = &world.model;
    model.plan(Answer::live(&["Hello ", "big ", "world"]));
    let replica = world.replica().await;
    world.show_prompt(&session, "go").await;
    model.go();
    world.wait_for_answers(&[&reply("Hello ")]).await;
    let next = world.replica().await;
    replica.stop().await;
    assert_eq!(world.slack.calls("chat.stopStream").len(), 0);
    // Without waiting for the first replica's lease or notice to run out.
    let taken_over = world.wait_for_follower(&session.storage_key);
    let taken_over = tokio::time::timeout(Duration::from_secs(10), taken_over);
    taken_over.await.expect("nobody takes over");
    for _ in 0..3 {
        model.go();
    }
    world.wait_for_answers(&[&reply("Hello big world")]).await;
    world.wait_until_done().await;
    world.wait_for_answers(&[&reply("Hello big world")]).await;
    assert_eq!(world.slack.calls("chat.startStream").len(), 1);
    next.stop().await;
}

/// Nobody knows whether Slack has the text, so it may be there twice.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hanging_call_does_not_hold_up_the_shutdown() {
    let Some(world) = World::start().await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let model = &world.model;
    model.plan(Answer::live(&["Hello ", "big ", "world"]));
    let replica = world.replica().await;
    world.show_prompt(&session, "go").await;
    model.go();
    world.wait_for_saved_passage("Hello ").await;
    world.slack.fail_next("chat.appendStream", FakeAnswer::Hang);
    let calls = world.writes();
    model.go();
    until("Slack is called", async || world.writes() > calls).await;
    let stopped = tokio::time::timeout(Duration::from_secs(10), replica.stop()).await;
    stopped.expect("the replica waits for Slack");
    let [record] = world.sync_records().await.try_into().unwrap();
    assert_eq!(record.passage, "Hello ");

    let _next = world.replica().await;
    for _ in 0..2 {
        model.go();
    }
    world.wait_for_answers(&[&reply("Hello big world")]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_replica_that_lost_its_lease_stops_writing() {
    let Some(world) = World::start().await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let model = &world.model;
    model.plan(Answer::live(&["Hello ", "big ", "world"]));
    let _replica = world.replica().await;
    world.show_prompt(&session, "go").await;
    model.go();
    world.wait_for_saved_passage("Hello ").await;

    let (leases, lease) = take_the_lease(&world).await;
    until("the replica lets go", async || {
        !world.is_followed(&session.storage_key).await
    })
    .await;
    let (saved, writes) = (world.sync_records().await, world.writes());
    for _ in 0..3 {
        model.go();
    }
    until("the turn is over", async || {
        let last = world.log(&session.storage_key).last_entry_async().await;
        matches!(last.unwrap(), Some((_, SessionLogEntry::TurnEnd { .. })))
    })
    .await;
    // Many times as long as the replica waits between two flushes.
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(world.writes(), writes);
    assert_eq!(world.sync_records().await, saved);

    leases.purge(&lease).await.unwrap();
    world.wait_for_answers(&[&reply("Hello big world")]).await;
}

/// The lease goes while Slack takes its time. Nobody knows whether Slack takes that text.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lease_lost_during_a_call_ends_the_call() {
    let Some(world) = World::start().await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let model = &world.model;
    model.plan(Answer::live(&["Hello ", "big ", "world"]));
    let replica = world.replica().await;
    world.show_prompt(&session, "go").await;
    model.go();
    world.wait_for_saved_passage("Hello ").await;

    world.slack.slow_down(Duration::from_secs(20));
    let writes = world.writes();
    model.go();
    until("Slack is called", async || world.writes() > writes).await;
    let (leases, lease) = take_the_lease(&world).await;
    // Long before the client gives up on the call.
    let let_go = until("the replica lets go", async || {
        !world.is_followed(&session.storage_key).await
    });
    let let_go = tokio::time::timeout(Duration::from_secs(8), let_go);
    let_go.await.expect("the replica waits for Slack");
    let saved = world.sync_records().await;
    model.go();
    model.go();
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(world.writes(), writes + 1);
    assert_eq!(world.sync_records().await, saved);
    replica.kill();

    world.slack.slow_down(Duration::ZERO);
    leases.purge(&lease).await.unwrap();
    let _next = world.replica().await;
    world.notify(&session.storage_key).await;
    let whole = reply("Hello big world");
    let repeated = reply("Hello big big world");
    until("the next replica shows the rest", async || {
        let shown = world.answers().concat();
        shown == whole || shown == repeated
    })
    .await;
}

/// Make the replica that follows the session lose its lease. Nobody gets it until the key that this
/// returns is purged.
async fn take_the_lease(world: &World) -> (kv::Store, String) {
    let leases = world.harnx.js.get_key_value("harnx_leases").await.unwrap();
    let lease = thread_lease(&leases).await;
    let held = leases.get(&lease).await.unwrap().unwrap();
    leases.put(&lease, held).await.unwrap();
    (leases, lease)
}

/// The key of the only lease on a thread's session.
async fn thread_lease(leases: &kv::Store) -> String {
    let keys: Vec<String> = leases.keys().await.unwrap().try_collect().await.unwrap();
    let scope = format!(
        "slack-{}-{}",
        thread().channel,
        thread().ts.replace('.', "-")
    );
    let mut leases = keys.into_iter().filter(|key| key.contains(&scope));
    leases.next().expect("somebody follows the session")
}

/// The replica is told of a new prompt after it found the session idle and before it says so to
/// NATS.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_notice_during_the_last_check_is_not_lost() {
    let Some(world) = World::start().await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let _replica = world.replica().await;
    world.prompt(&session, "go").await;
    let is_told = async |count| {
        until("the status is set", async || {
            world.times_set("active") == count
        })
        .await;
    };
    is_told(1).await;
    world.slack.slow_down(Duration::from_secs(2));
    is_told(2).await;
    world.prompt(&session, "go").await;
    until("the second turn is over", async || {
        world.model.finished() == 2
    })
    .await;
    assert_eq!(world.answers(), [reply("Done.")]);
    world.slack.slow_down(Duration::ZERO);
    world
        .wait_for_answers(&[&reply("Done."), &reply("Done.")])
        .await;
}

/// Otherwise it would hold the thread until its lease runs out, if it dies right then.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_replica_that_stops_takes_no_more_threads() {
    let Some(world) = World::start().await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    world.model.plan(Answer::live(&["Hello"]));
    let _replica = world.replica().await;
    world.show_prompt(&session, "go").await;
    let [record] = world.sync_records().await.try_into().unwrap();
    let stop = CancellationToken::new();
    stop.cancel();
    let deps = world.deps(quick()).await;
    // It would be `Busy` if it had asked for the lease that the other one has.
    let end = sync_thread(&deps, record, &stop, &|| ()).await.unwrap();
    assert_eq!(end, SyncEnd::StoppedEarly);
    world.model.go_on(2);
    world.wait_for_answers(&[&reply("Hello")]).await;
}
