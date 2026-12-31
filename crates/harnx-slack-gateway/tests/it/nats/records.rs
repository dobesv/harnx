// SPDX-License-Identifier: MIT OR Apache-2.0

//! What the gateway keeps about threads, and who may change it.

use super::inbox::support::{pass_on, Broker};
use futures_util::StreamExt;
use harnx_core::session_identity::session_key;
use harnx_slack_gateway::{
    records::{Records, SyncRecord, ThreadRecord, BUCKET},
    slack::ThreadRef,
};
use std::time::Duration;

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

async fn start() -> Option<(Broker, Records)> {
    let broker = Broker::start().await?;
    let records = Records::open(&broker.js, 1).await.unwrap();
    Some((broker, records))
}

fn thread(channel: &str) -> ThreadRef {
    ThreadRef {
        channel: channel.into(),
        ts: "1700000000.000100".into(),
    }
}

fn thread_record(session_id: &str) -> ThreadRecord {
    ThreadRecord {
        agent: "helper".into(),
        session_id: session_id.into(),
        storage_key: session_key(Some("helper"), session_id),
        user: "U1".into(),
        team: "T1".into(),
        session_created: true,
        first_message: "1700000000.000100".into(),
    }
}

fn sync_record(channel: &str, session_id: &str) -> SyncRecord {
    SyncRecord {
        thread: Some(thread(channel)),
        agent: "helper".into(),
        session_id: session_id.into(),
        ..Default::default()
    }
}

async fn put_raw(broker: &Broker, key: &str, value: &'static str) {
    let bucket = broker.js.get_key_value(BUCKET).await.unwrap();
    bucket.put(key, value.into()).await.unwrap();
}

#[tokio::test]
async fn a_thread_changes_only_from_what_was_read() {
    let Some((_broker, records)) = start().await else {
        return;
    };
    let (thread, one, two) = (thread("D1"), thread_record("s1"), thread_record("s2"));
    assert_eq!(records.thread(&thread).await.unwrap(), None);
    assert!(records.put_thread(&thread, Some(&one), &two).await.is_err());

    records.put_thread(&thread, None, &one).await.unwrap();
    assert!(records.put_thread(&thread, None, &two).await.is_err());
    assert_eq!(records.thread(&thread).await.unwrap(), Some(one.clone()));

    records.put_thread(&thread, Some(&one), &two).await.unwrap();
    records.put_thread(&thread, Some(&two), &two).await.unwrap();
    assert_eq!(records.thread(&thread).await.unwrap(), Some(two));
}

/// A replica of the next version may have written it.
#[tokio::test]
async fn an_unreadable_record_is_never_replaced() {
    let Some((broker, records)) = start().await else {
        return;
    };
    let (key, value) = ("threads.D1.1700000000-000100", "{\"agent\":7}");
    put_raw(&broker, key, value).await;
    assert!(records.thread(&thread("D1")).await.is_err());
    let new = thread_record("s1");
    let written = records.put_thread(&thread("D1"), None, &new).await;
    assert!(written.is_err());
    assert_eq!(raw(&broker, key).await, value);

    let (bad, good) = (sync_record("D1", "s1"), sync_record("D2", "s1"));
    let session = session_key(Some("helper"), "s1");
    let (key, value) = (format!("sync.{session}.D1.1700000000-000100"), "[7]");
    put_raw(&broker, &key, value).await;
    records.add_sync(&good).await.unwrap();
    assert!(records.sync(&bad).await.is_err());
    // The thread has a record, so there is nothing to add.
    records.add_sync(&bad).await.unwrap();
    assert!(records.put_sync(&bad, &bad).await.is_err());
    assert!(records.forget_sync(&bad).await.is_err());
    assert_eq!(raw(&broker, &key).await, value);
}

async fn raw(broker: &Broker, key: &str) -> String {
    let bucket = broker.js.get_key_value(BUCKET).await.unwrap();
    let value = bucket.get(key).await.unwrap().unwrap();
    String::from_utf8(value.to_vec()).unwrap()
}

#[tokio::test]
async fn only_the_record_that_was_read_is_forgotten() {
    let Some((_broker, records)) = start().await else {
        return;
    };
    let old = sync_record("D1", "s1");
    records.add_sync(&old).await.unwrap();
    let mut new = old.clone();
    new.position.entry = 3;
    records.put_sync(&old, &new).await.unwrap();
    assert!(records.forget_sync(&old).await.is_err());
    assert_eq!(records.sync(&old).await.unwrap(), Some(new.clone()));
    records.forget_sync(&new).await.unwrap();
    assert_eq!(records.sync(&new).await.unwrap(), None);
    records.forget_sync(&new).await.unwrap();
}

const WRITES: &str = "$KV.harnx_slack.sync";
const HELD: &str = "harnx.test.held_writes";
const PASSED_ON: &str = "harnx.test.passed_on_writes";

/// The replica that wanted to forget the record lost its connection meanwhile.
#[tokio::test]
async fn forgetting_that_reaches_nats_late_leaves_a_newer_record() {
    let rest = ".$1.$2.$3";
    let config = format!(
        "mappings: {{ \"{WRITES}.*.*.*\": \"{HELD}{rest}\", \
         \"{PASSED_ON}.*.*.*\": \"{WRITES}{rest}\" }}"
    );
    let Some(broker) = Broker::with_config(&config).await else {
        return;
    };
    let client = broker.js.client();
    let mut writes = client.subscribe(format!("{HELD}.>")).await.unwrap();
    client.flush().await.unwrap();
    let pass_on = async |write| pass_on(&client, write, HELD, PASSED_ON).await;
    let records = Records::open(&broker.js, 1).await.unwrap();
    let old = sync_record("D1", "s1");
    let mut new = old.clone();
    new.position.entry = 3;

    let adding = async { records.add_sync(&old).await.unwrap() };
    tokio::join!(adding, async {
        pass_on(writes.next().await.unwrap()).await
    });
    let (forgotten, ()) = tokio::join!(records.forget_sync(&old), async {
        let late = writes.next().await.unwrap();
        let replacing = async { records.put_sync(&old, &new).await.unwrap() };
        tokio::join!(replacing, async {
            pass_on(writes.next().await.unwrap()).await
        });
        pass_on(late).await;
    });
    assert!(forgotten.is_err());
    assert_eq!(records.sync(&old).await.unwrap(), Some(new));
}

#[tokio::test]
async fn a_session_has_the_sync_records_of_its_threads() {
    let Some((_broker, records)) = start().await else {
        return;
    };
    let key = session_key(Some("helper"), "s1");
    assert_eq!(records.sync_threads(&key).await.unwrap().records, []);
    let (one, two) = (sync_record("D1", "s1"), sync_record("D2", "s1"));
    for record in [&one, &two, &sync_record("D1", "s2")] {
        records.add_sync(record).await.unwrap();
    }
    assert_eq!(
        records.sync_threads(&key).await.unwrap().records,
        [one.clone(), two.clone()]
    );

    let mut later = one.clone();
    later.position.entry = 3;
    records.put_sync(&one, &later).await.unwrap();
    // Another replica's write that comes late, and adding what is there.
    assert!(records.put_sync(&one, &one).await.is_err());
    records.add_sync(&one).await.unwrap();
    assert_eq!(
        records.sync_threads(&key).await.unwrap().records,
        [later.clone(), two.clone()]
    );

    records.forget_sync(&later).await.unwrap();
    assert_eq!(records.sync_threads(&key).await.unwrap().records, [two]);
    records.add_sync(&one).await.unwrap();
    assert_eq!(records.sync_threads(&key).await.unwrap().records.len(), 2);
    for pattern in ["*", ">", ""] {
        assert!(records.sync_threads(pattern).await.is_err());
    }
}

#[tokio::test]
async fn recent_storage_keys_are_those_changed_lately() {
    let Some((_broker, records)) = start().await else {
        return;
    };
    assert!(records.recent_storage_keys(DAY).await.unwrap().is_empty());
    let forgotten = sync_record("D3", "s3");
    for record in [
        sync_record("D1", "s1"),
        sync_record("D2", "s1"),
        forgotten.clone(),
    ] {
        records.add_sync(&record).await.unwrap();
    }
    records.forget_sync(&forgotten).await.unwrap();
    let (thread, record) = (thread("D4"), thread_record("s4"));
    records.put_thread(&thread, None, &record).await.unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    records.add_sync(&sync_record("D5", "s5")).await.unwrap();

    let key = |id| session_key(Some("helper"), id);
    let all = records.recent_storage_keys(DAY).await.unwrap();
    assert_eq!(all, [key("s1"), key("s5")].into());
    let latest = records.recent_storage_keys(Duration::from_secs(1)).await;
    assert_eq!(latest.unwrap(), [key("s5")].into());
}
