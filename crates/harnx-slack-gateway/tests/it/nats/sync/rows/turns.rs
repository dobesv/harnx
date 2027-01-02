// SPDX-License-Identifier: MIT OR Apache-2.0

//! The rows of turns that follow each other.

use super::*;
use crate::{fake_slack::FakeAnswer, nats::sync::support::Replica};

/// The row as it is without the summary, which is only sent live.
fn unseen_row(number: u64, what: &str) -> FakeRow {
    let mut row = row(SLOW, DONE, &format!("{SLOW}: what: {what}"));
    row.id = format!("tool:{number}");
    row
}

impl World {
    async fn has_error(&self, session: &ThreadRecord) -> bool {
        let entries = self.log(&session.storage_key).load_events_async().await;
        let is_error = |entry: &SessionLogEntry| matches!(entry, SessionLogEntry::Error { .. });
        entries.unwrap().iter().any(|(_, entry)| is_error(entry))
    }

    /// A turn with a call whose message Slack doesn't finish. `leave` then ends the replica, and
    /// the session has another turn with a call before the next one comes.
    async fn leave_at_the_end(&self, leave: impl AsyncFnOnce(Replica)) {
        let session = self.followed_session("helper", "session-1").await;
        let replica = self.replica().await;
        self.slack.fail_next("chat.stopStream", FakeAnswer::Hang);
        self.model.plan(slow("", "dishes"));
        self.tools.go();
        self.prompt(&session, "go").await;
        until("the message is being finished", async || {
            self.slack.calls("chat.stopStream").len() == 1
        })
        .await;
        leave(replica).await;
        self.model.plan(slow("", "roof"));
        self.tools.go();
        self.prompt(&session, "again").await;
        self.wait_for_turn(&session, 2).await;

        let _next = self.replica().await;
        self.notify(&session.storage_key).await;
        self.wait_until_done().await;
        let texts = [answered("go", "Done."), answered("again", "Done.")];
        let shown = self.answers().concat().replace("\n\n", "");
        assert_eq!(shown, texts.concat().replace("\n\n", ""));
    }
}

/// A failed turn doesn't finish its message, so the next one goes on there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_after_a_failed_one_has_rows_of_its_own() {
    let Some(world) = World::with_tools(HELPER, "").await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    world.model.plan(slow("", "dishes"));
    world
        .model
        .plan(Answer::whole("").failing("the model is gone"));
    world.tools.go();
    world.prompt(&session, "go").await;
    until("the turn failed", async || world.has_error(&session).await).await;
    world.model.plan(slow("", "roof"));
    world.tools.go();
    world.prompt(&session, "again").await;
    world.wait_for_turn(&session, 1).await;

    let _replica = world.replica().await;
    world.notify(&session.storage_key).await;
    world.wait_until_done().await;
    let rows = [unseen_row(1, "dishes"), unseen_row(2, "roof")];
    assert_eq!(world.rows(), [rows]);
    assert!(world.record().await.rows.is_empty());
}

/// The record says that the turn is over, and the message is still open.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_replica_that_hands_over_at_the_end_keeps_the_rows_apart() {
    let Some(world) = World::with_tools(HELPER, "").await else {
        return;
    };
    world
        .leave_at_the_end(async |replica| replica.stop().await)
        .await;
    let rows = [slow_row(DONE), unseen_row(2, "roof")];
    assert_eq!(world.rows(), [rows]);
}

/// The next replica reads the end of the turn again, and finishes the message.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_crash_at_the_end_of_a_turn_loses_and_repeats_nothing() {
    let Some(world) = World::with_tools(HELPER, "").await else {
        return;
    };
    world.leave_at_the_end(async |replica| replica.kill()).await;
    assert_eq!(world.rows(), [[slow_row(DONE)], [unseen_row(1, "roof")]]);
}
