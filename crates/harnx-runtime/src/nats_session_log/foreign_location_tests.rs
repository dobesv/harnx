//! A stored log location is used only for the session it was minted for.
//! An earlier release let clients write any extension, so a record can name
//! another session's prefix; following it would read and append there.

use super::cohort_test_support::*;
use super::fenced_tests::user;
use super::*;
use crate::nats_admin::stream_missing;
use crate::session_log_layout::SessionLogLayout;

fn refused(error: &anyhow::Error, storage_key: &str) {
    let message = format!("{error:#}");
    assert!(
        message.contains(storage_key) && message.contains("does not belong to it"),
        "{message}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_record_pointing_at_another_sessions_log_is_refused() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let victim = cohort_log(&js, AGENT, &new_id()).await;
    for text in ["v1", "v2"] {
        victim.append_event_async(&user(text)).await.unwrap();
    }
    let victim_location = location_of(&js, &victim).await;

    let id = new_id();
    let forger = record(AGENT, &id, SessionLogLayout::Legacy);
    create_record(&js, &forger).await;
    put_record(&js, &with_location(&forger, &victim_location)).await;
    let key = forger.storage_key();
    let creating = NatsSessionLog::for_agent(js.clone(), AGENT, &id).with_replicas(1);
    let read_only = NatsSessionLog::for_agent(js.clone(), AGENT, &id);

    for log in [&read_only, &creating] {
        refused(&log.load_events_async().await.unwrap_err(), &key);
        refused(&log.last_entry_async().await.unwrap_err(), &key);
        refused(&log.load_entry_async(1).await.unwrap_err(), &key);
    }
    refused(
        &creating.append_event_async(&user("x")).await.unwrap_err(),
        &key,
    );
    match creating.append_fenced(&user("x"), 2, "forged").await {
        Err(error) => refused(&error, &key),
        Ok(_) => panic!("a fenced append through a forged location must fail"),
    }

    assert_eq!(
        victim.load_events_async().await.unwrap(),
        [(1, user("v1")), (2, user("v2"))],
        "the other session's log is untouched"
    );
    let legacy = js
        .get_stream(stream_name_for_session(&key))
        .await
        .expect_err("a refused location must not fall back to a legacy stream");
    assert!(stream_missing(&legacy.kind()), "{legacy:?}");
}
