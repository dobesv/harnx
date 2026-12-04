//! Bounded SSE serialization with explicit event and companion-unit boundaries.
//!
//! Transport Bytes are not events. Only `end` commits an SSE delimiter; only
//! `unit_end` permits shutdown between a snapshot and its required companions.

use bytes::Bytes;
use futures_util::Stream;
use serde::Serialize;
use std::{
    io::{self, Write},
    pin::Pin,
    task::{Context, Poll},
};
use tokio::sync::mpsc;

pub(crate) type OutputStream = Pin<Box<dyn Stream<Item = io::Result<OutputChunk>> + Send + Sync>>;
pub(crate) type ByteStream = Pin<Box<dyn Stream<Item = io::Result<Bytes>> + Send + Sync>>;

#[derive(Debug)]
pub(crate) struct OutputChunk {
    pub bytes: Bytes,
    pub end: bool,
    pub terminal: bool,
    pub unit_end: bool,
    /// Ordered delivery barrier; never signalled for discarded queued output.
    pub accepted: Option<tokio::sync::oneshot::Sender<()>>,
}

impl OutputChunk {
    pub(crate) fn complete(bytes: Bytes, terminal: bool) -> Self {
        Self {
            bytes,
            end: true,
            terminal,
            unit_end: true,
            accepted: None,
        }
    }
}

/// Queue payload <= chunk_bytes * queue_slots. One blocked send, the serializer's
/// current chunk, and the current decoded group are separate working-set costs.
#[derive(Clone, Copy)]
pub(crate) struct OutputBudget {
    pub chunk_bytes: usize,
    pub queue_slots: usize,
}

const DEFAULT_CHUNK_BYTES: usize = 16 * 1024;

impl Default for OutputBudget {
    fn default() -> Self {
        Self {
            chunk_bytes: DEFAULT_CHUNK_BYTES,
            queue_slots: 2,
        }
    }
}

pub(crate) struct SseWriter {
    tx: mpsc::Sender<io::Result<OutputChunk>>,
    chunk_bytes: usize,
}

impl SseWriter {
    pub(crate) async fn framed(
        &self,
        bytes: Bytes,
        terminal: bool,
        unit_end: bool,
    ) -> io::Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        let body = bytes
            .strip_suffix(b"\n\n")
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Incomplete SSE frame"))?;
        self.raw(body).await?;
        self.end_event(terminal, unit_end).await
    }

    pub(crate) async fn raw(&self, bytes: &[u8]) -> io::Result<()> {
        for chunk in bytes.chunks(self.chunk_bytes) {
            self.send(OutputChunk {
                bytes: Bytes::copy_from_slice(chunk),
                end: false,
                terminal: false,
                unit_end: false,
                accepted: None,
            })
            .await?;
        }
        Ok(())
    }

    /// Wait until earlier chunks have crossed the delivery owner. Lifecycle
    /// state must not change merely because bytes fit into the producer queue.
    pub(crate) async fn delivered(&self) -> io::Result<()> {
        let (accepted, delivery) = tokio::sync::oneshot::channel();
        self.send(OutputChunk {
            bytes: Bytes::new(),
            end: false,
            terminal: false,
            unit_end: false,
            accepted: Some(accepted),
        })
        .await?;
        delivery.await.map_err(|_| disconnected())
    }

    /// serde_json escapes into bounded chunks, never a whole-event String.
    /// A blocked serializer owns at most one value/group; receiver drop makes
    /// blocking_send fail, so no detached producer can continue after disconnect.
    pub(crate) async fn json<T: Serialize + Send + 'static>(&self, value: T) -> io::Result<()> {
        let tx = self.tx.clone();
        let chunk_bytes = self.chunk_bytes;
        tokio::task::spawn_blocking(move || {
            let mut sink = ChunkSink {
                tx,
                buffer: Vec::with_capacity(chunk_bytes),
                chunk_bytes,
            };
            serde_json::to_writer(&mut sink, &value).map_err(io::Error::other)?;
            sink.flush()
        })
        .await
        .map_err(io::Error::other)?
    }

    pub(crate) async fn end_event(&self, terminal: bool, unit_end: bool) -> io::Result<()> {
        // Split even the delimiter when configured with one-byte chunks. Mark
        // ownership only on the final LF, never on a partial terminal frame.
        self.raw(b"\n").await?;
        self.send(OutputChunk {
            bytes: Bytes::from_static(b"\n"),
            end: true,
            terminal,
            unit_end,
            accepted: None,
        })
        .await
    }

    /// Complete a multi-event hydration without adding another wire event.
    pub(crate) async fn end_unit(&self) -> io::Result<()> {
        self.send(OutputChunk {
            bytes: Bytes::new(),
            end: true,
            terminal: false,
            unit_end: true,
            accepted: None,
        })
        .await
    }

    pub(crate) async fn event<T: Serialize + Send + 'static>(
        &self,
        event: T,
        terminal: bool,
        unit_end: bool,
    ) -> io::Result<()> {
        self.raw(b"data: ").await?;
        self.json(event).await?;
        self.end_event(terminal, unit_end).await
    }

    async fn send(&self, chunk: OutputChunk) -> io::Result<()> {
        self.tx.send(Ok(chunk)).await.map_err(|_| disconnected())
    }
}

fn disconnected() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "SSE response dropped")
}

struct ChunkSink {
    tx: mpsc::Sender<io::Result<OutputChunk>>,
    buffer: Vec<u8>,
    chunk_bytes: usize,
}

impl Write for ChunkSink {
    fn write(&mut self, mut bytes: &[u8]) -> io::Result<usize> {
        if self.tx.is_closed() {
            return Err(disconnected());
        }
        let len = bytes.len();
        while !bytes.is_empty() {
            let count = bytes.len().min(self.chunk_bytes - self.buffer.len());
            self.buffer.extend_from_slice(&bytes[..count]);
            bytes = &bytes[count..];
            if self.buffer.len() == self.chunk_bytes {
                self.flush()?;
            }
        }
        Ok(len)
    }
    fn flush(&mut self) -> io::Result<()> {
        if !self.buffer.is_empty() {
            let bytes = Bytes::from(std::mem::replace(
                &mut self.buffer,
                Vec::with_capacity(self.chunk_bytes),
            ));
            self.tx
                .blocking_send(Ok(OutputChunk {
                    bytes,
                    end: false,
                    terminal: false,
                    unit_end: false,
                    accepted: None,
                }))
                .map_err(|_| disconnected())?;
        }
        Ok(())
    }
}

struct ProducerStream {
    rx: mpsc::Receiver<io::Result<OutputChunk>>,
    producer: tokio::task::JoinHandle<()>,
    finished: bool,
}

impl Stream for ProducerStream {
    type Item = io::Result<OutputChunk>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match self.rx.poll_recv(cx) {
            Poll::Ready(None) if !self.finished => {
                use std::future::Future;
                match Pin::new(&mut self.producer).poll(cx) {
                    Poll::Pending => Poll::Pending,
                    Poll::Ready(result) => {
                        self.finished = true;
                        Poll::Ready(result.err().map(|error| Err(io::Error::other(error))))
                    }
                }
            }
            result => result,
        }
    }
}
impl Drop for ProducerStream {
    fn drop(&mut self) {
        self.producer.abort();
    }
}

/// One producer per response, not one task per blocked send. Dropping the body
/// drops the receiver and aborts pending broker reads as well as async work.
pub(crate) fn produce<F, Fut>(budget: OutputBudget, produce: F) -> OutputStream
where
    F: FnOnce(SseWriter) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = io::Result<()>> + Send + 'static,
{
    assert!(budget.chunk_bytes > 0 && budget.queue_slots > 0);
    let (tx, rx) = mpsc::channel(budget.queue_slots);
    let errors = tx.clone();
    let producer = tokio::spawn(async move {
        if let Err(error) = produce(SseWriter {
            tx,
            chunk_bytes: budget.chunk_bytes,
        })
        .await
        {
            let _ = errors.send(Err(error)).await;
        }
    });
    Box::pin(ProducerStream {
        rx,
        producer,
        finished: false,
    })
}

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

#[cfg(test)]
mod tests;
