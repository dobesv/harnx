// SPDX-License-Identifier: MIT OR Apache-2.0

//! Sessions that are deleted, created again or compacted.

use super::{
    super::{inbox::support::until, prompt::support::reply},
    model::Answer,
    support::{answered, quoted, World},
};
use chrono::Utc;
use harnx_core::{
    message::{MessageContent, MessageRole},
    session::SessionLogEntry,
};
use harnx_runtime::{
    client::TestStateGuard,
    nats_session_metadata::session_listeners,
    session_follower::{SessionFollower, SessionPosition},
    test_utils::{MockClient, MockTurnBuilder},
};
use harnx_slack_gateway::{
    prompt::LISTENER,
    records::{OpenMessage, SyncRecord, ThreadRecord},
    render::CopyFilter,
};
use std::sync::Arc;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deleted_session_is_forgotten() {
    let Some(world) = World::start().await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let _replica = world.replica().await;
    world.prompt(&session, "go").await;
    let reply = answered("go", "Done.");
    world.wait_for_answers(&[&reply]).await;
    world.wait_until_done().await;
    world.delete_session(&session).await;
    world.notify(&session.storage_key).await;
    world.wait_until_done().await;
    assert_eq!(world.sync_records().await, []);
    assert_eq!(world.answers(), [reply]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_recreated_session_starts_from_the_beginning() {
    let Some(world) = World::start().await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let replica = world.replica().await;
    world.prompt(&session, "go").await;
    let old = answered("go", "Done.");
    world.wait_for_answers(&[&old]).await;
    world.wait_until_done().await;
    replica.stop().await;

    world.delete_session(&session).await;
    world.open_session("helper", "session-1").await;
    world.add_turn(&session, "start again", "New.").await;
    let _replica = world.replica().await;
    world.notify(&session.storage_key).await;
    let new = answered("start again", "New.");
    world.wait_for_answers(&[&old, &new]).await;
    world.wait_until_done().await;
    let metadata = world.metadata(&session.storage_key).await.unwrap();
    assert!(session_listeners(&metadata).unwrap().contains(LISTENER));

    world.add_turn(&session, "go", "Done.").await;
    world.notify(&session.storage_key).await;
    world.wait_for_answers(&[&old, &new, &old]).await;
}

/// The person has replied in the thread before anyone noticed that its session was deleted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deleted_session_leaves_the_sign_to_the_one_in_its_place() {
    let Some(world) = World::start().await else {
        return;
    };
    let old = world.followed_session("helper", "session-1").await;
    world.leave_unfinished().await;
    world.delete_session(&old).await;
    world.model.plan(Answer::live(&["Hello"]));
    world.pass_on(&reply("and now?")).await;

    let _replica = world.replica().await;
    world.notify(&old.storage_key).await;
    until("the old session is forgotten", async || {
        let threads = world.records.sync_threads(&old.storage_key).await;
        threads.unwrap().is_empty() && world.open_notices().await <= 1
    })
    .await;
    let finished = &world.slack.calls("chat.stopStream")[0];
    assert_eq!(finished["session_status"], "processing");
    assert_eq!(world.times_set("active"), 0);
    world.model.go_on(2);
    world.wait_until_done().await;
    assert_eq!(world.statuses().last().unwrap(), "active");
}

/// The one in its place has ended the sign, and then the old message is finished, which sets it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deleted_session_that_is_noticed_late_leaves_no_sign() {
    let Some(world) = World::start().await else {
        return;
    };
    let old = world.followed_session("helper", "session-1").await;
    world.leave_unfinished().await;
    world.delete_session(&old).await;
    let _replica = world.replica().await;
    world.pass_on(&reply("and now?")).await;
    until("the new session answers", async || {
        world.answers().concat().ends_with("Done.")
    })
    .await;
    world.wait_until_done().await;
    assert_eq!(world.statuses().last().unwrap(), "active");
    let ended = world.times_set("active");
    let old_message = "1700000030.000100";
    let finished = || {
        let calls = world.slack.calls("chat.stopStream").into_iter();
        let mut calls = calls.filter(|call| call["ts"] == old_message);
        calls.next()
    };
    assert_eq!(finished(), None);

    world.notify(&old.storage_key).await;
    until("the old message is finished", async || finished().is_some()).await;
    assert_eq!(finished().unwrap()["session_status"], "processing");
    world.wait_until_done().await;
    assert_eq!(world.sync_records_of(&old).await, 0);
    assert!(world.times_set("active") > ended);
    assert_eq!(world.statuses().last().unwrap(), "active");
}

impl World {
    async fn sync_records_of(&self, session: &ThreadRecord) -> usize {
        let threads = self.records.sync_threads(&session.storage_key).await;
        threads.unwrap().records.len()
    }

    /// Have the only sync record say that a message is being written.
    async fn leave_unfinished(&self) {
        let [record] = self.sync_records().await.try_into().unwrap();
        let message = OpenMessage {
            ts: "1700000030.000100".into(),
            started_at: Utc::now(),
            sent_chars: 5,
            stopped: false,
            ended: false,
            place: Default::default(),
            rows: Vec::new(),
        };
        let unfinished = SyncRecord {
            message: Some(message),
            ..record.clone()
        };
        self.records.put_sync(&record, &unfinished).await.unwrap();
    }

    /// Add a turn as if another client and a worker had. harnx itself refuses prompts for an hour
    /// after a session was deleted and created again, until its deletion markers are gone.
    async fn add_turn(&self, session: &ThreadRecord, prompt: &str, answer: &str) {
        let log = self.log(&session.storage_key);
        for (role, text) in [
            (MessageRole::User, prompt),
            (MessageRole::Assistant, answer),
        ] {
            let message = SessionLogEntry::Message {
                id: Some(format!("message-{text}")),
                role,
                content: MessageContent::Text(text.into()),
                timestamp: None,
                fence_token: None,
            };
            log.append_event_async(&message).await.unwrap();
        }
        self.end_turn(&session.storage_key).await;
    }
}

/// An agent that compacts its session before every turn.
pub const COMPACTING: &str = "compress_threshold: 1\n";

pub async fn summarizer() -> TestStateGuard<'static> {
    let summary = MockTurnBuilder::new().add_text_chunk("summary").build();
    let client = MockClient::builder().default_turn(summary).build();
    TestStateGuard::new(Some(Arc::new(client))).await
}

impl World {
    /// Run turns until the session was compacted and some of its messages copied. Returns what
    /// the thread shows then.
    async fn run_turns_with_compaction(&self, session: &ThreadRecord) -> Vec<String> {
        let mut expected = Vec::new();
        for turn in 1..=3 {
            let answer = format!("Answer {turn}.");
            self.model.plan(Answer::whole(&answer));
            self.prompt(session, &format!("question {turn}")).await;
            self.wait_for_turn(session, turn).await;
            expected.push(format!(
                "{}\n\n{answer}",
                quoted(&format!("question {turn}"))
            ));
        }
        let entries = self.log(&session.storage_key).load_events_async().await;
        let entries = entries.unwrap();
        let mut copies = CopyFilter::default();
        assert!(entries.iter().any(|(_, entry)| copies.is_copy(entry)));
        expected
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_compaction_posts_nothing_twice() {
    let _summarizer = summarizer().await;
    let Some(world) = World::with_helper(COMPACTING).await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let _replica = world.replica().await;
    let expected = world.run_turns_with_compaction(&session).await.concat();
    until("the thread has everything", async || {
        world.answers().concat() == expected
    })
    .await;
    world.wait_until_done().await;
    assert_eq!(world.answers().concat(), expected);
}

/// The next replica starts between the marker of the compaction and the copies.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_takeover_during_a_compaction_posts_nothing_twice() {
    let _summarizer = summarizer().await;
    let Some(world) = World::with_helper(COMPACTING).await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    world.run_turns_with_compaction(&session).await;
    let entries = world.log(&session.storage_key).load_events_async().await;
    let entries = entries.unwrap();
    let is_marker = |entry: &SessionLogEntry| matches!(entry, SessionLogEntry::Compress { .. });
    // The second of three, so that a prompt and an answer come after its copies.
    let mut markers = (0..entries.len()).filter(|index| is_marker(&entries[*index].1));
    let marker = markers.nth(1).unwrap();
    let js = world.harnx.js.clone();
    let follower = SessionFollower::open(js, &session.storage_key, Default::default());
    let log = follower.await.unwrap().position().log;

    let mut copies = CopyFilter::default();
    for (_, entry) in &entries[..=marker] {
        copies.is_copy(entry);
    }
    let [record] = world.sync_records().await.try_into().unwrap();
    let after_the_marker = SyncRecord {
        position: SessionPosition {
            entry: entries[marker].0,
            log,
        },
        copies,
        ..record.clone()
    };
    let saving = world.records.put_sync(&record, &after_the_marker);
    saving.await.unwrap();
    let _replica = world.replica().await;
    world.notify(&session.storage_key).await;
    world.wait_until_done().await;
    let shown = answered("question 3", "Answer 3.");
    assert_eq!(world.answers(), [shown]);
}
