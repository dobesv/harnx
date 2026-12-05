use super::ByteStream;

/// HTTP commitment starts when this response is returned, not on first body poll.
/// Keep unsubscribe ownership inside the body, including before its first poll.
pub(crate) fn response<G: Send + Sync + 'static>(
    stream: ByteStream,
    thread_id: &str,
    guard: G,
) -> Result<crate::AppResponse, http::Error> {
    use futures_util::StreamExt;
    use http_body_util::{BodyExt, StreamBody};
    let frames = stream.map(move |chunk| {
        let _guard = &guard;
        chunk.map(hyper::body::Frame::data)
    });
    http::Response::builder()
        .status(http::StatusCode::OK)
        .header("Content-Type", "text/event-stream")
        .header("Cache-Control", "no-cache")
        .header("Connection", "keep-alive")
        .header("X-Thread-Id", thread_id)
        .body(BodyExt::boxed(StreamBody::new(frames)))
}
