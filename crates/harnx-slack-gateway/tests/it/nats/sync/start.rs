// SPDX-License-Identifier: MIT OR Apache-2.0

//! Where a thread starts to show a session.

use super::{
    super::prompt::support::{first, reply, thread},
    model::Answer,
    support::{answered, World},
};
use harnx_slack_gateway::records::{Start, SyncRecord};

/// The thread's sync record was lost, so nobody knows what the thread shows already.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_to_an_old_session_does_not_show_its_history() {
    let Some(world) = World::start().await else {
        return;
    };
    let replica = world.replica().await;
    world.model.plan(Answer::whole("One."));
    world.pass_on(&first("hello")).await;
    world.wait_for_answers(&["One."]).await;
    world.wait_until_done().await;
    replica.stop().await;
    let [record] = world.sync_records().await.try_into().unwrap();
    world.records.forget_sync(&record).await.unwrap();
    // Nothing of this is shown, because it came before the message.
    let session = world.session().await;
    world.prompt(&session, "from elsewhere").await;
    world.wait_for_turn(&session, 2).await;

    world.model.plan(Answer::live(&["Three", "."]));
    world.pass_on(&reply("and now?")).await;
    let [record] = world.sync_records().await.try_into().unwrap();
    assert_eq!(record.start_at, Some(Start::Message(reply("").ts)));
    let _replica = world.replica().await;
    world.wait_for_follower(&session.storage_key).await;
    for _ in 0..3 {
        world.model.go();
    }
    world.wait_for_answers(&["One.", "Three."]).await;
    world.wait_until_done().await;

    // From then on the thread shows everything.
    world.prompt(&session, "go").await;
    let last = answered("go", "Done.");
    world.wait_for_answers(&["One.", "Three.", &last]).await;
    let [record] = world.sync_records().await.try_into().unwrap();
    assert_eq!(record.start_at, None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_session_is_shown_from_its_first_entry() {
    let Some(world) = World::start().await else {
        return;
    };
    world.pass_on(&first("hello")).await;
    let [record] = world.sync_records().await.try_into().unwrap();
    assert_eq!(record.start_at, None);
}

/// The record waits for a message that harnx never stored.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_later_message_starts_the_thread_too() {
    let Some(world) = World::start().await else {
        return;
    };
    world.pass_on(&first("hello")).await;
    let session = world.gateway.session().await;
    let [record] = world.sync_records().await.try_into().unwrap();
    let waiting = SyncRecord {
        start_at: Some(Start::Message("1700000030.000000".into())),
        ..record.clone()
    };
    world.records.put_sync(&record, &waiting).await.unwrap();
    let _replica = world.replica().await;
    world.wait_for_turn(&session, 1).await;
    world.wait_until_done().await;
    assert_eq!(world.slack.thread_text(&thread()), [""; 0]);
    world.pass_on(&reply("and now?")).await;
    world.wait_for_answers(&["Done."]).await;
}
