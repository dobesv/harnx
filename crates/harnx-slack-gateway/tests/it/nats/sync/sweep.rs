// SPDX-License-Identifier: MIT OR Apache-2.0

//! Which sessions the sweep has looked at again.

use super::{
    super::{
        inbox::support::{until, Log},
        prompt::support::{first, reply, thread},
    },
    model::Answer,
    support::{another_thread, answered, assert_not_logged, quick, World},
};
use harnx_core::{session::SessionLogEntry, tool::ToolCall};
use harnx_runtime::{
    nats_event_sink::events_subject, nats_session_metadata::SESSION_METADATA_BUCKET,
    session_follower::SessionPosition,
};
use harnx_slack_gateway::{
    inbox::{Attempt, HandleDm, Handled},
    prompt::LISTENER,
    records::{OpenMessage, SyncRecord, ThreadRecord, BUCKET},
    rows::Rows,
    sweep::sweep,
};
use std::time::{Duration, Instant};

impl World {
    /// A session whose thread shows all of it, and which no replica follows.
    async fn idle_session(&self) -> ThreadRecord {
        let session = self.followed_session("helper", "session-1").await;
        let replica = self.replica().await;
        self.prompt(&session, "go").await;
        self.wait_for_answers(&[&answered("go", "Done.")]).await;
        self.wait_until_done().await;
        replica.stop().await;
        session
    }

    /// Returns to how many sessions the sweep draws attention.
    async fn sweep(&self) -> usize {
        let before = self.notices_sent().await;
        let announced = sweep(&self.deps(quick()).await).await.unwrap();
        let sent = self.notices_sent().await - before;
        assert_eq!(sent, announced as u64);
        announced
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_thread_that_has_everything_is_left_alone() {
    let Some(world) = World::start().await else {
        return;
    };
    let session = world.idle_session().await;
    let calls = (world.writes(), world.statuses().len());
    let _replica = world.replica().await;
    assert_eq!(world.sweep().await, 0);
    world.wait_until_done().await;
    assert_eq!((world.writes(), world.statuses().len()), calls);

    // Nor is it behind when the last entry can't be read.
    world.add_unreadable_entry(&session).await;
    world.notify(&session.storage_key).await;
    world.wait_until_done().await;
    assert_eq!(world.sweep().await, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_thread_that_may_lack_something_is_looked_at_again() {
    let Some(world) = World::start().await else {
        return;
    };
    world.idle_session().await;
    let [record] = world.sync_records().await.try_into().unwrap();
    let position = record.position.clone();
    let behind = SessionPosition {
        entry: position.entry - 1,
        ..position.clone()
    };
    let another_log = serde_json::json!({
        "entry": position.entry,
        "log": { "layout": "cohort", "incarnation": "another" },
    });
    let message = OpenMessage {
        ts: "1800000000.000001".into(),
        started_at: chrono::Utc::now(),
        sent_chars: 2,
        stopped: false,
        ended: false,
        place: Default::default(),
        rows: Vec::new(),
    };
    let mut rows = Rows::default();
    let call = ToolCall::new("look".into(), serde_json::json!({}), None, None);
    rows.call(&[call]);
    let with_position = |position| SyncRecord {
        position,
        ..record.clone()
    };
    for (reason, changed) in [
        ("it is behind", with_position(behind)),
        (
            "it followed another log",
            with_position(serde_json::from_value(another_log).unwrap()),
        ),
        ("it was never followed", with_position(Default::default())),
        (
            "it followed a session that was deleted since",
            SyncRecord {
                session_created_at: Some(chrono::Utc::now()),
                ..record.clone()
            },
        ),
        (
            "a message is open",
            SyncRecord {
                message: Some(message),
                ..record.clone()
            },
        ),
        (
            "Slack lacks a row",
            SyncRecord {
                rows: rows.clone(),
                ..record.clone()
            },
        ),
        (
            "a passage is unfinished",
            SyncRecord {
                passage: "Do".into(),
                ..record.clone()
            },
        ),
    ] {
        world.records.put_sync(&record, &changed).await.unwrap();
        assert_eq!(world.sweep().await, 1, "{reason}");
        world.records.put_sync(&changed, &record).await.unwrap();
        assert_eq!(world.sweep().await, 0, "after {reason}");
    }
}

/// Nothing was written about the thread for longer than the sweep looks back, and then neither the
/// gateway's notice nor the worker's arrives.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_answer_in_a_thread_that_was_quiet_for_long_is_not_lost() {
    let notices = World::with_refusals("harnx.session_notices.slack", 1).await;
    let Some((world, refusals)) = notices else {
        return;
    };
    let replica = world.replica().await;
    world.pass_on(&first("hello")).await;
    world.wait_for_answers(&["Done."]).await;
    world.wait_until_done().await;
    replica.stop().await;
    let session = world.session().await;
    let mut deps = world.deps(quick()).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let begun = Instant::now();
    refusals.switch(true);
    let handler = world.renewing_handler();
    let handled = handler.handle(reply("still there?"), Attempt::Normal).await;
    assert_eq!(handled, Handled::Done);
    world.wait_for_turn(&session, 2).await;
    until("both notices are lost", async || refusals.count() == 2).await;
    refusals.switch(false);

    let _replica = world.replica().await;
    // The older record is from a second before.
    deps.timings.sweep.window = begun.elapsed() + Duration::from_millis(500);
    assert_eq!(sweep(&deps).await.unwrap(), 1);
    world.wait_for_answers(&["Done.", "Done."]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_without_a_listener_is_looked_at_again() {
    let Some(world) = World::start().await else {
        return;
    };
    let session = world.idle_session().await;
    let metadata = &world.harnx.metadata;
    let removing = metadata.remove_session_listener(&session.storage_key, LISTENER);
    removing.await.unwrap();
    assert_eq!(world.sweep().await, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deleted_session_is_looked_at_again() {
    let Some(world) = World::start().await else {
        return;
    };
    let session = world.idle_session().await;
    world.delete_session(&session).await;
    assert_eq!(world.sweep().await, 1);
}

/// The first session's record can't be read, and only the second is behind.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_that_cannot_be_checked_does_not_end_the_sweep() {
    let Some(world) = World::start().await else {
        return;
    };
    let sessions = [
        world.followed_session("helper", "session-1").await,
        world
            .session_for(another_thread(1), "helper", "session-2")
            .await,
    ];
    let mut keys = sessions.map(|session| session.storage_key);
    keys.sort();
    let bucket = world.harnx.js.get_key_value(SESSION_METADATA_BUCKET).await;
    let damaged = format!("sessions/{}/meta", keys[0]);
    bucket.unwrap().put(damaged, "{}".into()).await.unwrap();
    assert_eq!(world.sweep().await, 1);
}

/// A replica of the next version wrote the record of one thread. This one must leave the thread to
/// others, and still follow the thread it knows.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_thread_whose_record_cannot_be_read_waits_for_another_replica() {
    let Some(world) = World::start().await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let known = another_thread(1);
    let [record] = world.sync_records().await.try_into().unwrap();
    let key = format!("sync.{}.D1.1700000000-000100", session.storage_key);
    let bucket = world.harnx.js.get_key_value(BUCKET).await.unwrap();
    let newer = "{\"position\": \"new\"}";
    bucket.put(&key, newer.into()).await.unwrap();

    let replica = world.replica().await;
    world.notify(&session.storage_key).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(world.listens(&session).await);
    assert_eq!(world.open_notices().await, 1, "it is tried again");

    world.follow(&session, known.clone()).await;
    world.model.plan(Answer::whole("Done."));
    world.prompt(&session, "go").await;
    let text = answered("go", "Done.");
    world.wait_for_text_of(&known, &[&text]).await;
    assert_eq!(world.answers(), [""; 0]);
    assert_eq!(bucket.get(&key).await.unwrap().unwrap(), newer);
    assert_eq!(world.open_notices().await, 1, "it is tried again");
    replica.stop().await;

    let readable = serde_json::to_vec(&record).unwrap();
    bucket.put(&key, readable.into()).await.unwrap();
    let _newer = world.replica().await;
    world.wait_for_answers(&[&text]).await;
    world.wait_until_done().await;
    assert_eq!(record.thread, Some(thread()));
}

/// What can't be read may still have the text of a message.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_log_never_quotes_what_cannot_be_read() {
    let Some(world) = World::start().await else {
        return;
    };
    let logged = Log::install();
    let session = world.followed_session("helper", "session-1").await;
    let _replica = world.replica().await;
    world.model.plan(Answer::live(&["Done."]));
    world.show_prompt(&session, "go").await;
    let events = events_subject(&session.storage_key);
    let event = r#"{"after_seq": "private words"}"#;
    let client = world.harnx.js.client();
    client.publish(events, event.into()).await.unwrap();
    let has_logged = async |text: &str| {
        until(text, async || logged.text().contains(text)).await;
    };
    has_logged("skipping undecodable live event").await;
    world.model.go_on(2);
    world.wait_until_done().await;

    world
        .add_entry(&session, "type: message\nrole: private words")
        .await;
    world.notify(&session.storage_key).await;
    has_logged("skipping undecodable entry").await;
    world.wait_until_done().await;
    assert_not_logged(&logged, &["private"]);
}

impl World {
    pub async fn add_unreadable_entry(&self, session: &ThreadRecord) {
        self.add_entry(session, "type: message").await;
    }

    async fn add_entry(&self, session: &ThreadRecord, entry: &'static str) {
        let metadata = self.metadata(&session.storage_key).await.unwrap();
        let place = harnx_runtime::nats_session_metadata::session_log_location(&metadata);
        let place = place.unwrap().unwrap();
        let last = self.log(&session.storage_key).last_entry_async().await;
        let (last, _): (u64, SessionLogEntry) = last.unwrap().unwrap();
        let subject = place.entry_subject(last + 1);
        let stored = self.harnx.js.publish(subject, entry.into()).await;
        stored.unwrap().await.unwrap();
    }
}
