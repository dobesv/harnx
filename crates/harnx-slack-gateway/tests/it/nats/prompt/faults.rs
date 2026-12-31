// SPDX-License-Identifier: MIT OR Apache-2.0

//! Handling that is repeated, cut off or stuck.

use super::super::inbox::support::{pass_on, Log};
use super::support::{first, reply, stored, thread, Gateway, Setup, ACTIVATIONS, FIRST, REPLY};
use async_nats::jetstream;
use futures_util::StreamExt;
use harnx_slack_gateway::{
    inbox::{Attempt, HandleDm, Handled},
    records::{SyncRecord, ThreadRecord, BUCKET},
};
use std::time::Duration;

#[tokio::test]
async fn handling_an_event_twice_stores_one_prompt() {
    let Some(gateway) = Gateway::start().await else {
        return;
    };
    gateway.pass_on(&first("harnx/coder: hello")).await;
    let record = gateway.session().await;
    gateway.pass_on(&first("harnx/coder: hello")).await;
    let key = &record.storage_key;
    assert_eq!(gateway.prompts(key).await, stored(&[(FIRST, "hello")]));

    // Also when the reply is long over.
    gateway.end_turn(key).await;
    gateway.pass_on(&first("harnx/coder: hello")).await;
    assert_eq!(gateway.prompts(key).await, stored(&[(FIRST, "hello")]));
    assert_eq!(gateway.session().await, record);
    assert_eq!(gateway.sync_records().await.len(), 1);
}

#[tokio::test]
async fn a_crash_after_the_thread_record_reuses_its_session() {
    let Some(gateway) = Gateway::start().await else {
        return;
    };
    let record = ThreadRecord {
        agent: "coder".into(),
        session_id: "session-1".into(),
        storage_key: harnx_core::session_identity::session_key(Some("coder"), "session-1"),
        user: "U1".into(),
        team: "T1".into(),
        session_created: false,
        first_message: first("").ts,
    };
    let thread = thread();
    let written = gateway.records.put_thread(&thread, None, &record);
    written.await.unwrap();
    gateway.pass_on(&first("harnx/coder: hello")).await;

    assert_eq!(
        gateway.session().await,
        ThreadRecord {
            session_created: true,
            ..record.clone()
        }
    );
    assert_eq!(
        gateway.prompts(&record.storage_key).await,
        stored(&[(FIRST, "hello")])
    );
    assert!(gateway.answers().is_empty());
}

/// The sync loop's progress must survive the next DM.
#[tokio::test]
async fn an_existing_sync_record_is_kept() {
    let Some(gateway) = Gateway::start().await else {
        return;
    };
    gateway.pass_on(&first("hello")).await;
    let [old]: [SyncRecord; 1] = gateway.sync_records().await.try_into().unwrap();
    let mut new = old.clone();
    new.position.entry = 7;
    gateway.records.put_sync(&old, &new).await.unwrap();
    gateway.pass_on(&reply("and more")).await;
    assert_eq!(gateway.sync_records().await, [new]);
}

const HELD: &str = "harnx.test.held";
const PASSED_ON: &str = "harnx.test.passed_on";

/// A run of the sync loop that finds no session forgets the thread's record, and one that finds no
/// record removes the listener. Neither may leave the session without its thread.
#[tokio::test]
async fn the_sync_record_is_there_before_the_session_and_after_it() {
    let setup = Setup {
        broker_config: format!(
            "mappings: {{ \"$KV.harnx_sessions.*\": \"{HELD}.$1\", \
             \"{PASSED_ON}.*\": \"$KV.harnx_sessions.$1\" }}"
        ),
        ..Default::default()
    };
    let Some(gateway) = Gateway::with(setup).await else {
        return;
    };
    let client = gateway.broker.js.client();
    let mut writes = client.subscribe(format!("{HELD}.*")).await.unwrap();
    client.flush().await.unwrap();
    let pass_on = async |write| pass_on(&client, write, HELD, PASSED_ON).await;

    let handling = tokio::spawn({
        let handler = gateway.handler.clone();
        async move { handler.handle(first("hello"), Attempt::Normal).await }
    });
    let creation = tokio::time::timeout(Duration::from_secs(60), writes.next()).await;
    let creation = creation.expect("no session is created").unwrap();
    assert!(creation.subject.ends_with("/meta"), "{}", creation.subject);
    let [record]: [SyncRecord; 1] = gateway.sync_records().await.try_into().unwrap();
    gateway.records.forget_sync(&record).await.unwrap();
    pass_on(creation).await;
    let passing_on = async {
        while let Some(write) = writes.next().await {
            pass_on(write).await;
        }
    };
    tokio::select! {
        handled = handling => assert_eq!(handled.unwrap(), Handled::Done),
        () = passing_on => unreachable!("the subscription stays open"),
    }
    assert_eq!(gateway.sync_records().await, [record]);
}

const SAVED: &str =
    "I saved your message, but couldn't start the agent. Send me another message to try again.";

const UNSURE: &str =
    "I'm not sure your message got through. Check the thread before you send it again.";

/// The stream for activations as nobody can use it.
async fn break_activations(gateway: &Gateway) -> String {
    gateway.pass_on(&first("hello")).await;
    let js = &gateway.harnx.js;
    let name = js.stream_by_subject(ACTIVATIONS).await.unwrap();
    js.delete_stream(&name).await.unwrap();
    let config = jetstream::stream::Config {
        name: name.clone(),
        subjects: vec!["harnx.test.elsewhere".into()],
        ..Default::default()
    };
    js.create_stream(config).await.unwrap();
    name
}

#[tokio::test]
async fn a_failed_activation_is_repeated_without_a_second_prompt() {
    let Some(gateway) = Gateway::start().await else {
        return;
    };
    let broken = break_activations(&gateway).await;
    assert_eq!(gateway.handle(&reply("and more")).await, Handled::Retry);
    let key = gateway.session().await.storage_key;
    let both = stored(&[(FIRST, "hello"), (REPLY, "and more")]);
    assert_eq!(gateway.prompts(&key).await, both);

    gateway.harnx.js.delete_stream(&broken).await.unwrap();
    gateway.pass_on(&reply("and more")).await;
    assert_eq!(gateway.prompts(&key).await, both);
    assert!(gateway.answers().is_empty());
}

/// Sending it again would give the agent the message twice.
#[tokio::test]
async fn the_person_is_told_when_the_prompt_is_stored_but_nothing_runs_it() {
    let Some(gateway) = Gateway::start().await else {
        return;
    };
    break_activations(&gateway).await;
    let last = gateway.handle_last(&reply("and more")).await;
    assert_eq!(last, Handled::GivenUp);
    assert_eq!(gateway.answers(), [SAVED]);
    assert_eq!(gateway.statuses().last().unwrap(), "active");
}

/// The last attempt doesn't get as far as the one that stored the prompt.
#[tokio::test]
async fn the_person_is_told_that_an_earlier_attempt_stored_the_prompt() {
    let Some(gateway) = Gateway::start().await else {
        return;
    };
    break_activations(&gateway).await;
    assert_eq!(gateway.handle(&reply("and more")).await, Handled::Retry);
    gateway.refuse_records().await;
    // Replacing a record is tried for longer than this. No other step takes as long.
    let handler = gateway.impatient_handler(Duration::from_secs(5));
    let last = handler.handle(reply("and more"), Attempt::Last).await;
    assert_eq!(last, Handled::GivenUp);
    assert_eq!(gateway.answers(), [SAVED]);
}

/// The worker has the prompt and sends its own notice. Handling the message again could start
/// another session with it, when this one is deleted meanwhile.
#[tokio::test]
async fn a_message_is_done_when_only_the_notice_fails() {
    let setup = Setup {
        broker_config: "mappings: { \"harnx.session_notices.slack.*\": \"harnx.test.silent\" }"
            .into(),
        ..Default::default()
    };
    let Some(gateway) = Gateway::with(setup).await else {
        return;
    };
    // Publishing is tried for longer than this. No other step takes as long.
    let handler = gateway.impatient_handler(Duration::from_secs(5));
    let handled = handler.handle(first("hello"), Attempt::Normal).await;
    assert_eq!(handled, Handled::Done);
    let key = gateway.session().await.storage_key;
    assert!(!gateway.has_notice(&key).await);
    assert_eq!(gateway.prompts(&key).await, stored(&[(FIRST, "hello")]));
    assert!(gateway.answers().is_empty());
    assert_eq!(gateway.statuses(), ["processing"]);
}

/// harnx refuses the prompt's ID for good when the turn it joined ended before the prompt was in
/// the log, as after a crash between the two.
#[tokio::test]
async fn a_prompt_that_missed_the_turn_it_joined_is_still_added() {
    let Some(gateway) = Gateway::start().await else {
        return;
    };
    gateway.pass_on(&first("hello")).await;
    let key = gateway.session().await.storage_key;
    let metadata = &gateway.harnx.metadata;
    let joined = metadata.bind_prompt_admission(&key, REPLY, FIRST);
    joined.await.unwrap();
    gateway.end_turn(&key).await;

    for _ in 0..2 {
        gateway.pass_on(&reply("and more")).await;
        let again = format!("{REPLY}-2");
        assert_eq!(
            gateway.prompts(&key).await,
            stored(&[(FIRST, "hello"), (&again, "and more")])
        );
    }
}

/// Nobody answers a read of the gateway's records.
#[tokio::test]
async fn a_stuck_step_is_given_up() {
    let setup = Setup {
        broker_config:
            "mappings: { \"$JS.API.STREAM.MSG.GET.KV_harnx_slack\": \"harnx.test.silent\" }".into(),
        ..Default::default()
    };
    let Some(gateway) = Gateway::with(setup).await else {
        return;
    };
    let client = gateway.broker.js.client();
    let _silent = client.subscribe("harnx.test.silent").await.unwrap();
    client.flush().await.unwrap();
    let logged = Log::install();

    let handler = gateway.impatient_handler(Duration::from_millis(200));
    let handle = async |attempt| {
        let handling = handler.handle(first("a private matter"), attempt);
        let handled = tokio::time::timeout(Duration::from_secs(10), handling).await;
        handled.expect("the handler is stuck")
    };
    assert_eq!(handle(Attempt::Normal).await, Handled::Retry);
    assert!(gateway.answers().is_empty());

    // An earlier attempt may have stored the prompt, and nobody can look.
    assert_eq!(handle(Attempt::Last).await, Handled::GivenUp);
    assert_eq!(gateway.answers(), [UNSURE]);
    let logged = logged.text();
    assert!(logged.contains("E1"), "{logged}");
    assert!(!logged.contains("private"), "{logged}");
}

/// The sweep looks only at records that were written lately, if no notice arrives.
#[tokio::test]
async fn a_message_renews_an_old_sync_record() {
    let Some(gateway) = Gateway::start().await else {
        return;
    };
    gateway.pass_on(&first("hello")).await;
    let session = gateway.session().await;
    let records = gateway.sync_records().await;
    let young = gateway.sync_revision(&session).await;
    gateway.pass_on(&reply("and more")).await;
    assert_eq!(gateway.sync_revision(&session).await, young);

    let handler = gateway.renewing_handler();
    let handled = handler.handle(reply("and more"), Attempt::Normal).await;
    assert_eq!(handled, Handled::Done);
    assert!(gateway.sync_revision(&session).await > young);
    assert_eq!(gateway.sync_records().await, records);
}

/// Slack works, but the notice would come again with each retry.
#[tokio::test]
async fn a_deleted_session_is_not_announced_before_the_new_one_is_recorded() {
    let Some(gateway) = Gateway::start().await else {
        return;
    };
    gateway.pass_on(&first("hello")).await;
    gateway.delete_session(&gateway.session().await).await;
    gateway.refuse_records().await;
    // Replacing a record is tried for longer than this. No other step takes as long.
    let handler = gateway.impatient_handler(Duration::from_secs(5));
    let handled = handler.handle(reply("and more"), Attempt::Normal).await;
    assert_eq!(handled, Handled::Retry);
    assert!(gateway.answers().is_empty());
}

/// A replica of the next version may have written it, and can handle the message.
#[tokio::test]
async fn a_message_waits_when_the_threads_record_cannot_be_read() {
    let Some(gateway) = Gateway::start().await else {
        return;
    };
    let bucket = gateway.harnx.js.get_key_value(BUCKET).await.unwrap();
    let key = "threads.D1.1700000000-000100";
    let newer = "{\"agent\": 7}";
    bucket.put(key, newer.into()).await.unwrap();
    assert_eq!(gateway.handle(&first("hello")).await, Handled::Retry);
    assert!(gateway.answers().is_empty());
    assert_eq!(gateway.handle_last(&first("hello")).await, Handled::GivenUp);
    assert_eq!(gateway.answers(), [UNSURE]);
    assert_eq!(bucket.get(key).await.unwrap().unwrap(), newer);
}
