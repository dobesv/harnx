use super::*;
use futures_util::StreamExt;
use http_body_util::BodyExt;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

#[tokio::test]
async fn first_poll_failure_remains_http_body_error_after_response_commitment() {
    let output = produce(OutputBudget::default(), |_| async {
        Err(io::Error::other("source unavailable after preflight"))
    });
    let bytes = Box::pin(output.map(|chunk| chunk.map(|chunk| chunk.bytes)));
    let mut response = response(bytes, "thread", ()).unwrap();
    assert_eq!(response.status(), http::StatusCode::OK);
    assert!(response
        .body_mut()
        .frame()
        .await
        .unwrap()
        .unwrap_err()
        .to_string()
        .contains("source unavailable after preflight"));
}

#[tokio::test]
async fn producer_panic_is_body_failure_not_clean_eof() {
    let output = produce(OutputBudget::default(), |writer| async move {
        writer
            .raw(b"data: {\"type\":\"MESSAGES_SNAPSHOT\",\"messages\":[")
            .await?;
        panic!("producer panic during snapshot");
        #[allow(unreachable_code)]
        Ok(())
    });
    let mut response = response(
        Box::pin(output.map(|chunk| chunk.map(|chunk| chunk.bytes))),
        "thread",
        (),
    )
    .unwrap();
    let mut failed = false;
    let mut delivered = Vec::new();
    while let Some(frame) = response.body_mut().frame().await {
        match frame {
            Ok(frame) => delivered.extend(frame.into_data().unwrap()),
            Err(_) => {
                failed = true;
                break;
            }
        }
    }
    assert!(failed);
    assert!(!delivered.ends_with(b"\n\n"));
}

struct Dropped(Arc<AtomicUsize>);
impl Drop for Dropped {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn paused_response_bounds_queued_bytes_and_drop_cancels_producer_and_unsubscribes() {
    let sent = Arc::new(AtomicUsize::new(0));
    let stopped = Arc::new(AtomicUsize::new(0));
    let unsubscribed = Arc::new(AtomicUsize::new(0));
    let count = sent.clone();
    let producer_guard = Dropped(stopped.clone());
    let budget = OutputBudget {
        chunk_bytes: 7,
        queue_slots: 2,
    };
    let output = produce(budget, move |writer| async move {
        let _producer_guard = producer_guard;
        for _ in 0..100_000 {
            writer.raw(b"1234567").await?;
            count.fetch_add(1, Ordering::SeqCst);
        }
        Ok(())
    });
    let response = response(
        Box::pin(output.map(|chunk| chunk.map(|chunk| chunk.bytes))),
        "thread",
        Dropped(unsubscribed.clone()),
    )
    .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        while sent.load(Ordering::SeqCst) < budget.queue_slots {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    // Producer completed exactly queue_slots sends; another send has no credit.
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    assert_eq!(sent.load(Ordering::SeqCst), budget.queue_slots);
    drop(response); // Also tests dropping before the first body poll.
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        while stopped.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(unsubscribed.load(Ordering::SeqCst), 1);
    assert_eq!(sent.load(Ordering::SeqCst), budget.queue_slots);
}

#[tokio::test]
async fn json_serialization_survives_single_byte_utf8_escape_and_delimiter_splits() {
    let value =
        serde_json::json!({"type":"CUSTOM","name":"quoted \" \\ \n 雪🦀","value":"\u{0}\r\t"});
    let expected = value.clone();
    let mut output = produce(
        OutputBudget {
            chunk_bytes: 1,
            queue_slots: 1,
        },
        move |writer| async move { writer.event(value, false, true).await },
    );
    let mut bytes = Vec::new();
    let mut ends = 0;
    while let Some(chunk) = output.next().await {
        let chunk = chunk.unwrap();
        assert_eq!(chunk.bytes.len(), 1);
        ends += usize::from(chunk.end);
        if chunk.end {
            assert!(chunk.unit_end);
        }
        bytes.extend(chunk.bytes);
    }
    assert_eq!(ends, 1);
    assert!(bytes.ends_with(b"\n\n"));
    let actual: serde_json::Value = serde_json::from_slice(
        bytes
            .strip_prefix(b"data: ")
            .unwrap()
            .strip_suffix(b"\n\n")
            .unwrap(),
    )
    .unwrap();
    assert_eq!(actual, expected);
}

#[tokio::test]
async fn runtime_notes_materialized_writer_emits_complete_unit_without_raw_carrier() {
    use crate::transcript_snapshot::{HistorySnapshot, SnapshotFeatures};
    let snapshot = HistorySnapshot::default();
    let features = SnapshotFeatures::WITH_RUNTIME_NOTES;
    let mut output = produce(
        OutputBudget {
            chunk_bytes: 7,
            queue_slots: 1,
        },
        move |writer| async move {
            for event in snapshot.events_for(features) {
                writer.ag_ui_event(event, false, true).await?;
            }
            Ok(())
        },
    );
    let mut bytes = Vec::new();
    let mut units = 0;
    while let Some(chunk) = output.next().await {
        let chunk = chunk.unwrap();
        units += usize::from(chunk.unit_end);
        bytes.extend(chunk.bytes);
    }
    assert_eq!(units, 1);
    let events = crate::transcript_snapshot::tests::runtime_units::decode_chunks(&bytes);
    crate::transcript_snapshot::tests::runtime_units::assert_unit(
        &events,
        &HistorySnapshot::default(),
        features,
    );
    assert!(!String::from_utf8(bytes).unwrap().contains("rawEvent"));
}
