// SPDX-License-Identifier: MIT OR Apache-2.0

//! Replicas that die while the agent uses tools.

use super::*;
use crate::{
    fake_slack::FakeAnswer,
    nats::sync::support::{quick, Replica},
};
use harnx_slack_gateway::{sweep::sweep, sync::SyncTimings};
use std::time::Duration;

/// The calls that had rows.
fn row_calls(world: &World) -> usize {
    let methods = ["chat.startStream", "chat.appendStream", "chat.stopStream"];
    let calls = methods.iter().flat_map(|method| world.slack.calls(method));
    let with_rows = calls.filter(|call| call["chunks"].to_string().contains("task_update"));
    with_rows.count()
}

impl World {
    /// A turn whose model has said `I look.` and calls the slow tool with the next step.
    async fn turn_before_a_call(&self) -> (ThreadRecord, Replica) {
        let session = self.followed_session("helper", "session-1").await;
        let calling = Answer::live(&["I look."]);
        self.model
            .plan(calling.with_call(SLOW, json!({ "what": "dishes" })));
        // It will be killed, and must not save anything just before that.
        let timings = SyncTimings {
            first_retry: Duration::from_secs(60),
            longest_retry: Duration::from_secs(60),
            ..quick()
        };
        let replica = self.replica_with(timings, 50).await;
        self.show_prompt(&session, "go").await;
        self.model.go();
        self.wait_for_saved_passage("I look.").await;
        (session, replica)
    }

    async fn is_past_the_call(&self, session: &ThreadRecord) -> bool {
        let entries = self.log(&session.storage_key).load_events_async().await;
        let is_call = |entry: &SessionLogEntry| matches!(entry, SessionLogEntry::ToolCalls { .. });
        let position = self.record().await.position.entry;
        let entries = entries.unwrap();
        let call = entries.iter().find(|(_, entry)| is_call(entry));
        call.is_some_and(|(number, _)| *number <= position)
    }

    /// Have another replica go on until the turn is over.
    async fn take_over(&self, session: &ThreadRecord) {
        let _next = self.replica().await;
        self.notify(&session.storage_key).await;
        // Its details may lack the summary, which is only sent live.
        until("the row is there", async || {
            self.rows().concat().iter().any(|row| row.status == RUNNING)
        })
        .await;
        self.tools.go();
        self.wait_for_turn(session, 1).await;
        self.wait_until_done().await;
        let text = answered("go", "I look.\n\nDone.");
        assert_eq!(self.answers(), [text]);
        let [row] = self.rows().concat().try_into().unwrap();
        assert_eq!((row.title.as_str(), row.status.as_str()), (SLOW, DONE));
        assert_eq!(row.details.matches("dishes").count(), 1, "{}", row.details);
        assert!(self.record().await.rows.is_empty());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_gateway_settles_the_row_of_the_first() {
    let Some(world) = World::with_tools(HELPER, "").await else {
        return;
    };
    let (session, replica) = world.turn_before_a_call().await;
    world.model.go();
    world.wait_for_rows(&[slow_row(RUNNING)]).await;
    world.wait_for_saved_row("Slowly: dishes").await;
    replica.kill();
    world.take_over(&session).await;
    assert_eq!(world.rows(), [[slow_row(DONE)]]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_gateway_shows_a_row_the_first_could_not_send() {
    let Some(world) = World::with_tools(HELPER, "").await else {
        return;
    };
    let (session, replica) = world.turn_before_a_call().await;
    world.slack.fail_rows(FakeAnswer::Status(503));
    world.model.go();
    until("the row was tried", async || row_calls(&world) > 0).await;
    replica.kill();
    assert!(world.is_past_the_call(&session).await);
    assert_eq!(world.rows(), [[]]);
    world.slack.stop_failing();
    world.take_over(&session).await;
}

/// Nobody notices the end of the first replica but the sweep.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_sweep_repairs_rows_that_were_never_sent() {
    let Some(world) = World::with_tools(HELPER, "").await else {
        return;
    };
    let (session, replica) = world.turn_before_a_call().await;
    world.slack.fail_rows(FakeAnswer::Status(503));
    world.model.go();
    world.tools.wait_for(1).await;
    world.tools.go();
    let text = answered("go", "I look.\n\nDone.");
    world.wait_for_answers(&[&text]).await;
    world.wait_for_turn(&session, 1).await;
    until("only the row is left", async || {
        let record = world.record().await;
        let (last, _) = world
            .log(&session.storage_key)
            .last_entry_async()
            .await
            .unwrap()
            .unwrap();
        record.position.entry == last && record.message.is_none()
    })
    .await;
    replica.kill();
    until("it is dead", async || {
        !world.is_followed(&session.storage_key).await
    })
    .await;
    world.slack.stop_failing();
    assert!(!world.record().await.rows.is_empty());
    let deps = world.deps(quick()).await;
    assert_eq!(sweep(&deps).await.unwrap(), 1);
    let _next = world.replica().await;
    let line = [slow_row(DONE)];
    world.wait_for_rows(&line).await;
    world.wait_until_done().await;
    assert_eq!(world.answers().concat(), text);
    assert_eq!(sweep(&deps).await.unwrap(), 0);
}

/// The first replica has read the call, but could not save that. So it hasn't told Slack either.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_crash_between_a_call_and_its_record_loses_and_repeats_nothing() {
    let Some((world, refusals)) = World::with_tools_and_refusals(HELPER).await else {
        return;
    };
    let (session, replica) = world.turn_before_a_call().await;
    refusals.switch(true);
    world.model.go();
    world.tools.wait_for(1).await;
    until("a save was refused", async || refusals.count() > 0).await;
    replica.kill();
    assert!(!world.is_past_the_call(&session).await);
    refusals.switch(false);
    world.take_over(&session).await;
}

/// The first replica waits for Slack, which never got the row.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_crash_between_a_call_and_its_row_loses_and_repeats_nothing() {
    let Some(world) = World::with_tools(HELPER, "").await else {
        return;
    };
    let (session, replica) = world.turn_before_a_call().await;
    world.slack.fail_rows(FakeAnswer::Hang);
    world.model.go();
    until("Slack is called", async || row_calls(&world) == 1).await;
    assert!(
        world.is_past_the_call(&session).await,
        "saved before the call"
    );
    replica.kill();
    assert!(!world.record().await.rows.is_empty());
    world.slack.stop_failing();
    world.take_over(&session).await;
}

/// The first replica has read the result, but could not save that.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_crash_between_a_result_and_its_record_loses_and_repeats_nothing() {
    let Some((world, refusals)) = World::with_tools_and_refusals(HELPER).await else {
        return;
    };
    let (session, replica) = world.turn_before_a_call().await;
    // The turn stays open after the result.
    world.model.plan(Answer::live(&["Done."]));
    world.model.go();
    world.wait_for_rows(&[slow_row(RUNNING)]).await;
    world.wait_for_saved_row("Slowly: dishes").await;
    let before = world.record().await;
    refusals.switch(true);
    world.tools.go();
    until("a save was refused", async || refusals.count() > 0).await;
    replica.kill();
    refusals.switch(false);
    assert_eq!(world.record().await, before);
    world.model.go_on(2);

    let _next = world.replica().await;
    world.notify(&session.storage_key).await;
    world.wait_for_turn(&session, 1).await;
    world.wait_until_done().await;
    assert_eq!(world.answers(), [answered("go", "I look.\n\nDone.")]);
    assert_eq!(world.rows(), [[slow_row(DONE)]]);
    assert!(world.record().await.rows.is_empty());
}

/// Slack has a lasting problem with the rows. The sweep looks at the thread again until it hasn't
/// changed for a while.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_sweep_gives_up_on_rows_that_slack_never_takes() {
    let Some(world) = World::with_tools(HELPER, "").await else {
        return;
    };
    world.slack.fail_rows(FakeAnswer::Status(503));
    let session = world.followed_session("helper", "session-1").await;
    world.model.plan(slow("I look.", "dishes"));
    world.tools.go();
    world.prompt(&session, "go").await;
    world.wait_for_turn(&session, 1).await;
    let deps = world.deps(quick()).await;
    let mut revisions = Vec::new();
    let mut tries = 0;
    for _ in 0..2 {
        let replica = world.replica().await;
        world.notify(&session.storage_key).await;
        until("the text is done with", async || {
            let record = world.record().await;
            record.message.is_none() && record.position.entry > 0
        })
        .await;
        until("the rows are tried", async || row_calls(&world) > tries).await;
        replica.stop().await;
        tries = row_calls(&world);
        revisions.push(world.sync_revision(&session).await);
        assert_eq!(sweep(&deps).await.unwrap(), 1);
    }
    assert_eq!(revisions[0], revisions[1], "a try changes nothing");
    assert_eq!(world.answers().concat(), answered("go", "I look.\n\nDone."));
    let mut later = quick();
    later.sweep.window = std::time::Duration::ZERO;
    assert_eq!(sweep(&world.deps(later).await).await.unwrap(), 0);
}
