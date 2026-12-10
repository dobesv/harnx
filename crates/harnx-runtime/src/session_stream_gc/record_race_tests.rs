//! A record created for an orphan `SESSION_` stream's key after the guarded
//! delete's own record read. The delete is paused at the info request for
//! the stream ([`super::paused_stream_info`]) while the test writes the
//! record; the cascade's entry then finds it and leaves everything.

use super::paused_stream_info::{change_while_paused, paused_at_own_stream_info};
use super::*;
use crate::nats_session_log::cohort_test_support::{new_id, put_record, record, AGENT};
use crate::nats_session_log::subject_for_session;
use crate::session_log_layout::SessionLogLayout;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_record_created_after_the_record_read_keeps_the_stream() {
    let metadata = record(AGENT, &new_id(), SessionLogLayout::Legacy);
    let key = metadata.storage_key();
    let Some((_server, js, pause)) = paused_at_own_stream_info(&key).await else {
        return;
    };
    let stream_name = stream_name_for_session(&key);
    // Created and written without an info request, which would be the one
    // paused.
    js.create_stream(jetstream::stream::Config {
        name: stream_name.clone(),
        subjects: vec![subject_for_session(&key)],
        ..Default::default()
    })
    .await
    .unwrap();
    for entry in ["first", "second"] {
        js.publish(subject_for_session(&key), entry.into())
            .await
            .unwrap()
            .await
            .unwrap();
    }
    let metadata_store = SessionMetadataStore::ensure(&js, 1).await.unwrap();
    let ctx = StreamGcContext::from_parts(js.clone(), metadata_store, None);
    let window = OrphanStreamCleanupWindow {
        now_unix_secs: chrono::Utc::now().timestamp().unsigned_abs() + 2 * 24 * 60 * 60,
        idle_secs: 24 * 60 * 60,
    };

    // The guarded delete finds no record; the session is created before the
    // stream's age is answered.
    let (deleted, ()) = tokio::join!(
        ctx.delete_guarded(&key, window),
        change_while_paused(pause, put_record(&js, &metadata))
    );

    assert_eq!(deleted.unwrap(), GuardedOrphanDelete::MetadataPresent);
    let mut stream = js.get_stream(&stream_name).await.unwrap();
    assert_eq!(stream.info().await.unwrap().state.messages, 2);
    assert!(ctx.metadata_present(&key).await.unwrap());
}
