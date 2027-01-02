// SPDX-License-Identifier: MIT OR Apache-2.0

//! A tool that asks a person first. The worker lets go of the session until there is an answer.

use super::*;
use crate::{
    fake_slack::FakeAnswer,
    nats::sync::{support::quick, tools::ASKING},
};
use harnx_core::interaction::InteractionResponse;
use harnx_runtime::interactions::derive_pending_interactions;
use harnx_slack_gateway::sweep::sweep;

/// The row of the call that asks.
fn asking_row(note: &str, status: &str) -> FakeRow {
    let details = format!("{ASKING}: what: dishes");
    row(&format!("{ASKING}{note}"), status, &details)
}

impl World {
    async fn approve(&self, session: &ThreadRecord) {
        let entries = self.log(&session.storage_key).load_events_async().await;
        let pending = derive_pending_interactions(&entries.unwrap()).unwrap();
        let [question] = pending.try_into().unwrap();
        let answer = InteractionResponse {
            action: "approve".into(),
            data: Default::default(),
            note: None,
        };
        let client = self.open_session(&session.agent, &session.session_id).await;
        let deciding =
            client.decide_interaction(&question.interaction_id, question.request_seq, &answer);
        deciding.await.unwrap();
    }

    /// Forget what was said in the session, as a client does. Returns the number of the entry.
    async fn clear(&self, session: &ThreadRecord) -> u64 {
        let log = self.log(&session.storage_key);
        let clear = log.append_event_async(&SessionLogEntry::Clear);
        let number = clear.await.unwrap();
        self.notify(&session.storage_key).await;
        number
    }

    /// The same while the worker goes on with the turn. No record says that the gateway has read
    /// the entry.
    async fn clear_while_it_works(&self, session: &ThreadRecord) {
        self.clear(session).await;
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }

    /// Plan a call with the ID of the one that waits.
    fn plan_the_same_id(&self) {
        let same_id = format!("call-{ASKING}");
        self.model.plan(slow_as(&same_id, "", "roof"));
        self.tools.go();
    }

    /// Wait for the row of the call that was given up and that of the next call. When the first one
    /// was sent decides about the second one's number.
    async fn wait_for_both_rows(&self) {
        let title = format!("{ASKING} (stopped)");
        let expected = [(title.as_str(), FAILED), (SLOW, DONE)];
        until("each call has a row", async || {
            let rows = self.rows().concat();
            let shown = rows
                .iter()
                .map(|row| (row.title.as_str(), row.status.as_str()));
            shown.eq(expected)
        })
        .await;
        self.wait_until_no_row_is_left().await;
    }

    async fn wait_until_no_row_is_left(&self) {
        until("no row is left", async || {
            self.record().await.rows.is_empty()
        })
        .await;
    }

    /// Start a turn whose tool asks a person, and wait until its message is done with.
    async fn wait_for_a_question(&self, session: &ThreadRecord) {
        let asking = Answer::whole("").with_call(ASKING, json!({ "what": "dishes" }));
        self.model.plan(asking);
        self.prompt(session, "go").await;
        until("the message is done with", async || {
            let record = self.record().await;
            record.message.is_none() && !record.rows.is_empty()
        })
        .await;
    }

    /// The worker looks at the session again and again, and each time the gateway gets a notice.
    async fn wait_for_another_look(&self) {
        let notices = self.notices_sent().await;
        let is_seen_again = async || self.last_handled_notice().await > notices;
        until("the gateway has looked again", is_seen_again).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_that_waits_for_approval_waits_in_the_thread() {
    let Some(world) = World::with_tools(HELPER, "").await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let _replica = world.replica().await;
    world.wait_for_a_question(&session).await;
    let waiting = asking_row(" (waiting)", DONE);
    assert_eq!(world.rows(), [std::slice::from_ref(&waiting)]);
    let stops = world.slack.calls("chat.stopStream");
    assert_eq!(stops.len(), 1, "{stops:?}");
    let [question] = world.answers().try_into().unwrap();
    assert!(question.contains("_Waiting for an answer in the session._"));
    let deps = world.deps(quick()).await;
    assert_eq!(sweep(&deps).await.unwrap(), 0, "it has all there is");

    let writes = world.writes();
    world.wait_for_another_look().await;
    assert_eq!(world.writes(), writes);

    world.approve(&session).await;
    world.wait_for_answers(&[&question, "Done."]).await;
    world.wait_until_done().await;
    assert_eq!(world.rows(), [[waiting], [asking_row("", DONE)]]);
    assert!(world.record().await.rows.is_empty());
    assert_eq!(sweep(&deps).await.unwrap(), 0);
}

/// Slack has the row, so there is nothing to send again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_that_waits_and_cannot_be_finished_is_not_sent_again() {
    let Some(world) = World::with_tools(HELPER, "").await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    world.slack.break_down("chat.stopStream");
    let _replica = world.replica().await;
    world.wait_for_a_question(&session).await;
    let deps = world.deps(quick()).await;
    assert_eq!(sweep(&deps).await.unwrap(), 0, "it has all there is");
    world.wait_for_another_look().await;
    let running = asking_row("", RUNNING);
    assert_eq!(world.rows(), [std::slice::from_ref(&running)]);

    world.slack.stop_failing();
    world.approve(&session).await;
    world.wait_for_turn(&session, 1).await;
    world.wait_until_done().await;
    assert_eq!(world.rows(), [[running], [asking_row("", DONE)]]);
    assert!(world.record().await.rows.is_empty());
}

/// Nobody will answer then, and the log says nothing more about the call. The worker may still answer
/// the prompt from before, so whichever turn comes first makes the next call.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cleared_session_ends_the_row_of_a_call_that_waits() {
    let Some(world) = World::with_tools(HELPER, "").await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let _replica = world.replica().await;
    world.wait_for_a_question(&session).await;
    world.plan_the_same_id();
    world.clear(&session).await;
    world.prompt(&session, "again").await;

    let waiting = asking_row(" (waiting)", DONE);
    let stopped = asking_row(" (stopped)", FAILED);
    let next = row(SLOW, DONE, "Slowly: roof");
    world.wait_for_rows(&[waiting, stopped, next]).await;
    world.wait_until_no_row_is_left().await;
}

/// The gateway finds the question and the clear in the log, and never saw the session idle between
/// them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_replica_that_comes_later_ends_the_row_of_a_cleared_session() {
    let Some(world) = World::with_tools(HELPER, "").await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    world
        .model
        .plan(Answer::whole("").with_call(ASKING, json!({ "what": "dishes" })));
    world.prompt(&session, "go").await;
    until("the session waits", async || {
        let entries = world.log(&session.storage_key).load_events_async().await;
        let waits =
            |entry: &SessionLogEntry| matches!(entry, SessionLogEntry::SuspensionReady { .. });
        entries.unwrap().iter().any(|(_, entry)| waits(entry))
    })
    .await;
    world.plan_the_same_id();
    world.clear(&session).await;
    world.prompt(&session, "again").await;
    world.wait_for_turn(&session, 1).await;

    let _replica = world.replica().await;
    world.notify(&session.storage_key).await;
    world.wait_for_both_rows().await;
}

/// It is sent once Slack takes it, as it is then.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_clear_ends_a_row_that_slack_has_not_taken() {
    let Some(world) = World::with_tools(HELPER, "").await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    world.slack.fail_rows(FakeAnswer::Status(503));
    let _replica = world.replica().await;
    world.wait_for_a_question(&session).await;
    world.plan_the_same_id();
    let clear = world.clear(&session).await;
    until("the gateway has read on", async || {
        world.record().await.position.entry >= clear
    })
    .await;
    world.slack.stop_failing();
    world.prompt(&session, "again").await;
    world.wait_for_both_rows().await;
}

/// The worker doesn't stop for a clear.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_clear_while_the_model_writes_changes_nothing() {
    let Some(world) = World::start().await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let _replica = world.replica().await;
    world
        .model
        .plan(Answer::live(&["One. ", "Two. ", "Three."]));
    world.show_prompt(&session, "go").await;
    world.model.go();
    world.wait_for_saved_passage("One. ").await;
    world.clear_while_it_works(&session).await;
    world.model.go_on(3);
    world.wait_for_turn(&session, 1).await;
    world.wait_until_done().await;
    assert_eq!(world.answers(), [answered("go", "One. Two. Three.")]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_clear_while_a_tool_runs_changes_nothing() {
    let Some(world) = World::with_tools(HELPER, "").await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let _replica = world.replica().await;
    world.model.plan(slow("", "dishes"));
    world.prompt(&session, "go").await;
    world.tools.wait_for(1).await;
    world.wait_for_rows(&[slow_row(RUNNING)]).await;
    world.clear_while_it_works(&session).await;
    world.tools.go();
    world.wait_for_turn(&session, 1).await;
    world.wait_until_done().await;
    assert_eq!(world.rows(), [[slow_row(DONE)]]);
    assert_eq!(world.answers(), [answered("go", "Done.")]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cleared_session_adds_nothing_to_its_thread() {
    let Some(world) = World::start().await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let _replica = world.replica().await;
    world.model.plan(Answer::whole("Hello."));
    world.prompt(&session, "go").await;
    world.wait_for_answers(&[&answered("go", "Hello.")]).await;
    world.wait_for_turn(&session, 1).await;
    world.wait_until_done().await;
    let (writes, position) = (world.writes(), world.record().await.position);
    world.clear(&session).await;
    until("the gateway has read on", async || {
        world.record().await.position != position
    })
    .await;
    world.wait_until_done().await;
    assert_eq!(world.writes(), writes);
}
