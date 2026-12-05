//! A process that has never looked a cohort session up takes it for a
//! legacy one, finds no `SESSION_<hash>` stream, and only then reads the
//! record. Every public operation must get to the cohort log that way, and
//! none may leave a legacy stream behind.

use super::cohort_test_support::*;
use super::fenced_tests::user;
use super::location::forget;
use super::*;
use crate::nats_admin::stream_missing;
use crate::session_log_layout::SessionLogLayout;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cold_process_uses_the_cohort_log_and_makes_no_legacy_stream() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let id = new_id();
    create_record(&js, &record(AGENT, &id, SessionLogLayout::Cohort)).await;
    let creating = NatsSessionLog::for_agent(js.clone(), AGENT, &id).with_replicas(1);
    let read_only = NatsSessionLog::for_agent(js.clone(), AGENT, &id);
    let key = creating.storage_key().to_owned();
    let cold = || forget(&key);

    cold();
    assert_eq!(creating.append_event_async(&user("1")).await.unwrap(), 1);
    cold();
    assert!(matches!(
        creating.append_fenced(&user("2"), 1, "two").await.unwrap(),
        FencedAppend::Appended(2)
    ));
    cold();
    assert_eq!(
        creating
            .append_event_with_expected_last_sequence_async(&user("3"), 2)
            .await
            .unwrap(),
        3
    );
    cold();
    assert_eq!(
        creating
            .append_event_with_message_id_async(&user("4"), "four")
            .await
            .unwrap(),
        4
    );

    let all: Vec<_> = (1..=4).map(|n| (n, user(&n.to_string()))).collect();
    for log in [&read_only, &creating] {
        cold();
        assert_eq!(log.load_events_async().await.unwrap(), all, "load");
        cold();
        assert_eq!(log.load_events_after_async(2).await.unwrap(), all[2..]);
        cold();
        assert_eq!(log.replay_from_async(3).await.unwrap(), vec![user("4")]);
        cold();
        assert_eq!(log.load_events_at_least_async(4).await.unwrap(), all);
        cold();
        assert_eq!(log.load_events_latest_async().await.unwrap(), all);
        cold();
        assert_eq!(
            log.load_events_latest_required_async().await.unwrap(),
            all,
            "required"
        );
        cold();
        let window = log.load_window_async(Some(2), Some(3)).await.unwrap();
        assert_eq!(window.entries, all[1..3], "window");
        cold();
        assert_eq!(log.load_entry_async(3).await.unwrap(), Some(user("3")));
        cold();
        assert_eq!(log.last_entry_async().await.unwrap(), Some(all[3].clone()));
    }

    let legacy = js
        .get_stream(stream_name_for_session(&key))
        .await
        .expect_err("a cohort session must not get its own stream");
    assert!(stream_missing(&legacy.kind()), "{legacy:?}");
}

/// Answer the first `STREAM.INFO` for `stream` with "cluster not available",
/// and forward every other JetStream request made under the `FAULT` prefix.
async fn fail_first_lookup_of(client: async_nats::Client, stream: String) {
    use futures_util::StreamExt;
    let mut requests = client.subscribe("FAULT.>").await.unwrap();
    client.flush().await.unwrap();
    tokio::spawn(async move {
        let lookup = format!("FAULT.STREAM.INFO.{stream}");
        let mut failed = false;
        while let Some(request) = requests.next().await {
            let Some(reply) = request.reply.clone() else {
                continue;
            };
            let payload = if !failed && request.subject.as_str() == lookup {
                failed = true;
                serde_json::to_vec(&serde_json::json!({"error": {
                    "code": 503,
                    "err_code": 10008,
                    "description": "injected: cluster not available",
                }}))
                .unwrap()
                .into()
            } else {
                let api = request.subject.as_str().replacen("FAULT.", "$JS.API.", 1);
                client.request(api, request.payload).await.unwrap().payload
            };
            client.publish(reply, payload).await.unwrap();
        }
    });
}

/// A lookup of the session's own stream that fails is retried from the
/// top, so the stream is never created before the record is read.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_stream_lookup_does_not_create_a_legacy_stream() {
    let Some((server, js)) = broker().await else {
        return;
    };
    let id = new_id();
    let metadata = record(AGENT, &id, SessionLogLayout::Cohort);
    create_record(&js, &metadata).await;
    let key = metadata.storage_key();
    let proxy = async_nats::connect(server.url()).await.unwrap();
    fail_first_lookup_of(proxy, stream_name_for_session(&key)).await;
    let faulty = jetstream::with_prefix(js.client(), "FAULT");
    let log = NatsSessionLog::for_agent(faulty, AGENT, &id).with_replicas(1);

    assert_eq!(log.append_event_async(&user("1")).await.unwrap(), 1);
    let stored = js
        .get_stream(&location_in(&metadata).stream)
        .await
        .unwrap()
        .get_last_raw_message_by_subject(&location_in(&metadata).entry_subject(1))
        .await;
    assert!(stored.is_ok(), "the entry is in the cohort log: {stored:?}");
    let legacy = js
        .get_stream(stream_name_for_session(&key))
        .await
        .expect_err("a cohort session must not get its own stream");
    assert!(stream_missing(&legacy.kind()), "{legacy:?}");
}
