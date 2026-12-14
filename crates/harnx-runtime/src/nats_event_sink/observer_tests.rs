//! `SessionObserver::refresh_identity` checks a session's identity without
//! reading its log, and still refuses a session deleted and created again.
//! The counting tests watch a cohort session's tail reads from a second
//! connection.
use super::*;
use crate::nats_session_log::cohort_test_support::{
    another_incarnation, broker, create_record, new_id, re_create_at, record, session_with_entries,
    subscribe_registered, AGENT,
};
use crate::nats_session_log::{stream_name_for_session, ObserverIdentityLost};
use crate::nats_session_metadata::{SessionMetadata, SessionMetadataStore};
use crate::session_log_layout::SessionLogLayout;
use futures_util::StreamExt;
use harnx_core::event::NoticeEvent;
use harnx_core::message::{MessageContent, MessageRole};
use harnx_core::session::SessionLogEntry;

const WAIT: Duration = Duration::from_secs(10);

/// Requests for one stored message; the stream's name follows the prefix.
const MSG_GET: &str = "$JS.API.STREAM.MSG.GET.";

async fn attach(js: &jetstream::Context, metadata: &SessionMetadata) -> SessionObserver {
    let store = SessionMetadataStore::ensure(js, 1).await.unwrap();
    SessionObserver::attach(
        js.clone(),
        &metadata.storage_key(),
        store,
        metadata.created_at,
    )
    .await
    .unwrap()
}

/// Every subject the broker routes, seen from a connection of its own and
/// registered before the test acts.
async fn watch_everything(server_url: &str) -> async_nats::Subscriber {
    let client = async_nats::connect(server_url).await.unwrap();
    subscribe_registered(&client, ">").await
}

/// MSG.GET requests for a cohort stream that `observed` saw before a marker
/// published on `calls`, the connection the observer uses. The broker
/// delivers one connection's messages in the order it received them, so
/// the marker comes after every request that connection sent first. A
/// record read is the same request on a `KV_` stream and is not counted.
async fn tail_reads_until_marker(
    observed: &mut async_nats::Subscriber,
    calls: &async_nats::Client,
) -> usize {
    let marker = calls.new_inbox();
    calls.publish(marker.clone(), "".into()).await.unwrap();
    calls.flush().await.unwrap();
    let mut reads = 0;
    loop {
        let message = tokio::time::timeout(WAIT, observed.next())
            .await
            .expect("the marker arrives")
            .expect("the subscription stays open");
        let subject = message.subject.as_str();
        if subject == marker {
            return reads;
        }
        if subject
            .strip_prefix(MSG_GET)
            .is_some_and(|stream| stream.starts_with("SESSIONS_"))
        {
            reads += 1;
        }
    }
}

/// A cohort session holding two entries, an observer attached to it, and a
/// watch on every subject that starts after the attachment's own tail read.
async fn watched_cohort(
    js: &jetstream::Context,
    server_url: &str,
) -> (SessionMetadata, SessionObserver, async_nats::Subscriber) {
    let (metadata, _) = session_with_entries(js, 2).await;
    let observer = attach(js, &metadata).await;
    let observed = watch_everything(server_url).await;
    (metadata, observer, observed)
}

#[track_caller]
fn assert_identity_lost(result: Result<()>, case: &str) {
    let error = result.expect_err(case);
    assert!(
        error.downcast_ref::<ObserverIdentityLost>().is_some(),
        "{case}: refused for another reason: {error:#}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_cohort_identity_refresh_reads_no_tail() {
    let Some((server, js)) = broker().await else {
        return;
    };
    let (_, mut observer, mut observed) = watched_cohort(&js, server.url()).await;

    for _ in 0..3 {
        observer.refresh_identity().await.unwrap();
    }
    assert_eq!(
        tail_reads_until_marker(&mut observed, &js.client()).await,
        0
    );

    observer.capture_cut().await.unwrap();
    assert!(
        tail_reads_until_marker(&mut observed, &js.client()).await >= 1,
        "a cut reads the tail, so the counter sees tail reads"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_cohort_advisory_intake_reads_no_tail() {
    let Some((server, js)) = broker().await else {
        return;
    };
    let (metadata, mut observer, mut observed) = watched_cohort(&js, server.url()).await;

    let envelope = AdvisoryEnvelope::new(2, AgentEvent::Notice(NoticeEvent::Info("hi".into())));
    js.client()
        .publish(
            events_subject(&metadata.storage_key()),
            envelope.to_bytes().unwrap().into(),
        )
        .await
        .unwrap();
    let taken = tokio::time::timeout(WAIT, observer.next())
        .await
        .expect("the advisory arrives")
        .unwrap()
        .expect("the subscription stays open");
    assert_eq!(taken.after_seq, 2);
    assert_eq!(
        tail_reads_until_marker(&mut observed, &js.client()).await,
        0
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_identity_refresh_refuses_a_session_created_again() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (metadata, location) = session_with_entries(&js, 2).await;
    let mut observer = attach(&js, &metadata).await;
    observer.refresh_identity().await.unwrap();

    re_create_at(&js, &metadata, &another_incarnation(&location)).await;
    assert_identity_lost(observer.refresh_identity().await, "created again");
}

/// Append one entry to a legacy session's log through a handle that creates
/// its stream when it is missing.
async fn append_legacy(js: &jetstream::Context, storage_key: &str) {
    let entry = SessionLogEntry::Message {
        id: None,
        role: MessageRole::User,
        content: MessageContent::Text("hello".into()),
        timestamp: None,
        fence_token: None,
    };
    NatsSessionLog::new_with_replicas(js.clone(), storage_key, 1)
        .append_event_async(&entry)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_legacy_identity_refresh_adopts_then_pins_the_stream() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let metadata = record(AGENT, &new_id(), SessionLogLayout::Legacy);
    create_record(&js, &metadata).await;
    let key = metadata.storage_key();
    let mut observer = attach(&js, &metadata).await;

    append_legacy(&js, &key).await;
    observer.refresh_identity().await.unwrap();

    js.delete_stream(stream_name_for_session(&key))
        .await
        .unwrap();
    append_legacy(&js, &key).await;
    assert_identity_lost(observer.refresh_identity().await, "stream created again");
}
