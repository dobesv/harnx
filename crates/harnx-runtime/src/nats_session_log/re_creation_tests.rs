//! A session deleted and created again on the same day keeps its stream and
//! prefix. A handle that cached the old location must notice the new
//! incarnation at every tail it reads while appending, not only the first.

use super::cohort_test_support::*;
use super::fenced_tests::user;
use super::*;
use crate::nats_session_metadata::SessionMetadata;
use crate::session_log_layout::{CohortLocation, SessionLogLayout};

/// A handle holding the position of the entry it wrote publishes on it
/// without reading the tail; the refusal is its first sight of the new
/// incarnation.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refusal_by_a_re_created_session_follows_it() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let id = new_id();
    let metadata = record(AGENT, &id, SessionLogLayout::Cohort);
    create_record(&js, &metadata).await;
    let key = metadata.storage_key();
    let log = NatsSessionLog::for_agent(js.clone(), AGENT, &id).with_replicas(1);
    assert!(matches!(
        log.append_fenced(&user("old 1"), 0, "one").await.unwrap(),
        FencedAppend::Appended(1)
    ));

    let new = another_incarnation(&location_in(&metadata));
    re_create_at(&js, &metadata, &new).await;
    store_directly(&js, &new, 1, &new.message_id(&key, "first"), &user("1")).await;

    for (number, caller) in [(2, "second"), (3, "third")] {
        match log.append_fenced(&user(caller), number - 1, caller).await {
            Ok(FencedAppend::Appended(appended)) => assert_eq!(appended, number),
            Ok(FencedAppend::Conflict { entries }) => {
                panic!("append after {} was a conflict: {entries:?}", number - 1)
            }
            Err(error) => panic!("append after {} failed: {error:#}", number - 1),
        }
        assert_eq!(
            tail_message_id(&js, &new).await,
            new.message_id(&key, caller)
        );
    }
}

/// Forward every JetStream request made under the `FAULT` prefix. Between
/// the server's answer to a read of `old`'s tail and its delivery, change
/// the log as other processes would: before the first answer is delivered
/// another writer appends entry 2, so the append's first round loses; before
/// the second (the read after the refusal) the session is created again at
/// `new` and its entry 1 written.
async fn lose_a_round_to_a_re_creation(
    client: async_nats::Client,
    metadata: SessionMetadata,
    old: CohortLocation,
    new: CohortLocation,
) {
    use futures_util::StreamExt;
    let js = jetstream::new(client.clone());
    let mut requests = client.subscribe("FAULT.>").await.unwrap();
    client.flush().await.unwrap();
    let key = metadata.storage_key();
    tokio::spawn(async move {
        let tail_read = format!("FAULT.STREAM.MSG.GET.{}", old.stream);
        let filter = old.entries_filter();
        let mut tail_reads = 0;
        while let Some(request) = requests.next().await {
            let Some(reply) = request.reply.clone() else {
                continue;
            };
            let api = request.subject.as_str().replacen("FAULT.", "$JS.API.", 1);
            let body = String::from_utf8_lossy(&request.payload).into_owned();
            let answer = client.request(api, request.payload).await.unwrap().payload;
            if request.subject.as_str() == tail_read
                && body.contains("last_by_subj")
                && body.contains(&filter)
            {
                tail_reads += 1;
                if tail_reads == 1 {
                    let theirs = old.message_id(&key, "theirs");
                    store_directly(&js, &old, 2, &theirs, &user("old 2")).await;
                } else if tail_reads == 2 {
                    re_create_at(&js, &metadata, &new).await;
                    let first = new.message_id(&key, "first");
                    store_directly(&js, &new, 1, &first, &user("1")).await;
                }
            }
            client.publish(reply, answer).await.unwrap();
        }
    });
}

/// An unfenced append that loses a round retries after the new tail; when
/// the session was created again in between, that tail is the new
/// incarnation's and the append follows it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unfenced_append_re_created_between_rounds_follows_it() {
    let Some((server, js)) = broker().await else {
        return;
    };
    let id = new_id();
    let metadata = record(AGENT, &id, SessionLogLayout::Cohort);
    create_record(&js, &metadata).await;
    let key = metadata.storage_key();
    let plain = NatsSessionLog::for_agent(js.clone(), AGENT, &id).with_replicas(1);
    assert_eq!(plain.append_event_async(&user("old 1")).await.unwrap(), 1);

    let old = location_in(&metadata);
    let new = another_incarnation(&old);
    let proxy = async_nats::connect(server.url()).await.unwrap();
    lose_a_round_to_a_re_creation(proxy, metadata, old, new.clone()).await;
    let faulty = jetstream::with_prefix(js.client(), "FAULT");
    let log = NatsSessionLog::for_agent(faulty, AGENT, &id).with_replicas(1);

    let appended = log
        .append_event_with_message_id_async(&user("2"), "mine")
        .await
        .unwrap();
    assert_eq!(appended, 2);
    assert_eq!(
        tail_message_id(&js, &new).await,
        new.message_id(&key, "mine")
    );
}
