use super::*;
use crate::{
    ag_ui_lifecycle::LiveStreamGuard,
    serve_shutdown::StreamDrainConfig,
    sse_output::{self, OutputChunk},
};
use http_body_util::BodyExt;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::mpsc;

fn fixture() -> (
    crate::AppResponse,
    mpsc::Sender<io::Result<OutputChunk>>,
    ServeShutdown,
) {
    let (tx, rx) = mpsc::channel(2);
    let shutdown = ServeShutdown::new(
        StreamDrainConfig::new(Duration::from_millis(5), Duration::from_millis(5)).unwrap(),
    );
    let stream = close_output_on_shutdown(
        Box::pin(tokio_stream::wrappers::ReceiverStream::new(rx)),
        Arc::new(Mutex::new(LiveStreamGuard::default())),
        shutdown.clone(),
        "thread",
        "run",
    );
    (
        sse_output::response(stream, "thread", ()).unwrap(),
        tx,
        shutdown,
    )
}

async fn data(response: &mut crate::AppResponse) -> Bytes {
    response
        .body_mut()
        .frame()
        .await
        .unwrap()
        .unwrap()
        .into_data()
        .unwrap()
}
fn partial(bytes: &'static [u8]) -> OutputChunk {
    OutputChunk {
        bytes: Bytes::from_static(bytes),
        end: false,
        terminal: false,
        unit_end: false,
        accepted: None,
        delivered: None,
        admission: None,
    }
}

#[tokio::test]
async fn shutdown_mid_snapshot_finishes_required_reasoning_before_reconnect_error() {
    let (mut response, tx, shutdown) = fixture();
    tx.send(Ok(partial(
        b"data: {\"type\":\"MESSAGES_SNAPSHOT\",\"messages\":[",
    )))
    .await
    .unwrap();
    let mut bytes = data(&mut response).await.to_vec();
    shutdown.begin(Duration::from_secs(1));
    assert!(
        tokio::time::timeout(Duration::from_millis(15), response.body_mut().frame())
            .await
            .is_err()
    );
    tx.send(Ok(OutputChunk {
        bytes: Bytes::from_static(b"]}\n\n"),
        end: true,
        terminal: false,
        unit_end: false,
        accepted: None,
        delivered: None,
        admission: None,
    }))
    .await
    .unwrap();
    bytes.extend(data(&mut response).await);
    assert!(
        tokio::time::timeout(Duration::from_millis(15), response.body_mut().frame())
            .await
            .is_err(),
        "snapshot delimiter is not the negotiated companion decision boundary"
    );
    tx.send(Ok(OutputChunk::complete(
        Bytes::from_static(
            b"data: {\"type\":\"CUSTOM\",\"name\":\"history_reasoning\",\"value\":{}}\n\n",
        ),
        false,
    )))
    .await
    .unwrap();
    bytes.extend(data(&mut response).await);
    bytes.extend(data(&mut response).await);
    assert!(response.body_mut().frame().await.is_none());
    let text = std::str::from_utf8(&bytes).unwrap();
    let frames: Vec<serde_json::Value> = text
        .split("\n\n")
        .filter(|frame| !frame.is_empty())
        .map(|frame| serde_json::from_str(frame.strip_prefix("data: ").unwrap()).unwrap())
        .collect();
    assert_eq!(frames.len(), 3);
    assert_eq!(frames[0]["type"], "MESSAGES_SNAPSHOT");
    assert_eq!(frames[1]["name"], "history_reasoning");
    assert_eq!(frames[2]["type"], "RUN_ERROR");
}

#[tokio::test]
async fn shutdown_deadline_aborts_partial_json_without_injected_run_error() {
    let (mut response, tx, shutdown) = fixture();
    tx.send(Ok(partial(
        b"data: {\"type\":\"MESSAGES_SNAPSHOT\",\"messages\":[",
    )))
    .await
    .unwrap();
    let bytes = data(&mut response).await;
    shutdown.begin(Duration::from_millis(25));
    let error = tokio::time::timeout(Duration::from_secs(1), response.body_mut().frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert!(!bytes
        .windows(b"RUN_ERROR".len())
        .any(|row| row == b"RUN_ERROR"));
    assert!(!bytes.ends_with(b"\n\n"));
    assert!(response.body_mut().frame().await.is_none());
}

#[tokio::test]
async fn split_terminal_owns_stream_only_after_final_delimiter() {
    let (mut response, tx, shutdown) = fixture();
    tx.send(Ok(partial(b"data: {\"type\":\"RUN_FINISHED\"}\n")))
        .await
        .unwrap();
    let mut bytes = data(&mut response).await.to_vec();
    shutdown.begin(Duration::from_secs(1));
    assert!(
        tokio::time::timeout(Duration::from_millis(15), response.body_mut().frame())
            .await
            .is_err()
    );
    tx.send(Ok(OutputChunk {
        bytes: Bytes::from_static(b"\n"),
        end: true,
        terminal: true,
        unit_end: true,
        accepted: None,
        delivered: None,
        admission: None,
    }))
    .await
    .unwrap();
    bytes.extend(data(&mut response).await);
    assert!(response.body_mut().frame().await.is_none());
    assert_eq!(bytes, b"data: {\"type\":\"RUN_FINISHED\"}\n\n");
}

#[tokio::test]
async fn shutdown_at_safe_boundary_emits_one_reconnect_terminal() {
    let (mut response, _tx, shutdown) = fixture();
    shutdown.begin(Duration::from_secs(1));
    let bytes = data(&mut response).await;
    assert!(std::str::from_utf8(&bytes).unwrap().contains("RUN_ERROR"));
    assert!(response.body_mut().frame().await.is_none());
}

#[tokio::test]
async fn unfinished_producer_eof_is_body_error() {
    let (mut response, tx, _shutdown) = fixture();
    tx.send(Ok(partial(b"data: {"))).await.unwrap();
    data(&mut response).await;
    drop(tx);
    assert_eq!(
        response
            .body_mut()
            .frame()
            .await
            .unwrap()
            .unwrap_err()
            .kind(),
        io::ErrorKind::UnexpectedEof
    );
    assert!(response.body_mut().frame().await.is_none());
}

#[tokio::test]
async fn expired_shutdown_deadline_wins_even_when_more_partial_bytes_are_ready() {
    let (mut response, tx, shutdown) = fixture();
    tx.send(Ok(partial(b"data: {"))).await.unwrap();
    data(&mut response).await;
    shutdown.begin(Duration::ZERO);
    tx.send(Ok(partial(b"\"type\":"))).await.unwrap();
    assert_eq!(
        response
            .body_mut()
            .frame()
            .await
            .unwrap()
            .unwrap_err()
            .kind(),
        io::ErrorKind::TimedOut
    );
    assert!(response.body_mut().frame().await.is_none());
}

#[tokio::test]
async fn advisory_admission_rechecks_interrupt_at_first_http_byte() {
    for cancel in [false, true] {
        let live = harnx_runtime::nats_event_sink::LiveEventState::default();
        let delivered = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let producer_live = live.clone();
        let producer_delivered = delivered.clone();
        let (queued, ready) = tokio::sync::oneshot::channel();
        let stream = sse_output::produce(
            sse_output::OutputBudget {
                chunk_bytes: 7,
                queue_slots: 2,
            },
            move |writer| async move {
                let _ = queued.send(());
                for delta in ["first", "second"] {
                    let live = producer_live.clone();
                    let delivered = producer_delivered.clone();
                    let frame = format!(
                        "data: {{\"type\":\"TEXT_MESSAGE_CONTENT\",\"delta\":\"{delta}\"}}\n\n"
                    );
                    writer
                        .framed_checked(
                            frame.into(),
                            false,
                            true,
                            move || live.should_render_after(10, 10),
                            move || {
                                delivered.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            },
                        )
                        .await?;
                }
                writer
                    .framed(
                        Bytes::from_static(b"data: {\"type\":\"RUN_FINISHED\"}\n\n"),
                        true,
                        true,
                    )
                    .await
            },
        );
        let shutdown = ServeShutdown::new(StreamDrainConfig::default());
        let stream = close_output_on_shutdown(
            stream,
            Arc::new(Mutex::new(LiveStreamGuard::default())),
            shutdown,
            "thread",
            "run",
        );
        let response = sse_output::response(stream, "thread", ()).unwrap();
        ready.await.unwrap();
        // Producer has run while HTTP has never been polled. Cancellation
        // retires its queued advisory, not only future intake.
        if cancel {
            live.accept_interrupt(11);
        }
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let body = std::str::from_utf8(&body).unwrap();
        assert_eq!(body.contains("first"), !cancel, "{body}");
        assert_eq!(body.contains("second"), !cancel, "{body}");
        assert_eq!(
            delivered.load(std::sync::atomic::Ordering::SeqCst),
            if cancel { 0 } else { 2 }
        );
        assert_eq!(body.matches("RUN_FINISHED").count(), 1);
        for frame in body.split("\n\n").filter(|part| !part.is_empty()) {
            serde_json::from_str::<serde_json::Value>(frame.strip_prefix("data: ").unwrap())
                .unwrap();
        }
    }
}
