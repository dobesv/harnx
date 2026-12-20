//! Bounded SSE serialization with explicit event and companion-unit boundaries.
//!
//! Transport Bytes are not events. Only `end` commits an SSE delimiter; only
//! `unit_end` permits shutdown between a snapshot and its required companions.

mod producer;
use producer::ProducerStream;

mod chunk_sink;
use chunk_sink::ChunkSink;

use bytes::Bytes;
use futures_util::Stream;
use serde::Serialize;
use std::{
    io::{self, Write},
    pin::Pin,
};
use tokio::sync::mpsc;

pub(crate) type OutputStream = Pin<Box<dyn Stream<Item = io::Result<OutputChunk>> + Send + Sync>>;
pub(crate) type ByteStream = Pin<Box<dyn Stream<Item = io::Result<Bytes>> + Send + Sync>>;

pub(crate) struct OutputChunk {
    pub bytes: Bytes,
    pub end: bool,
    pub terminal: bool,
    pub unit_end: bool,
    /// Ordered delivery barrier; never signalled for discarded queued output.
    pub accepted: Option<tokio::sync::oneshot::Sender<()>>,
    pub delivered: Option<Box<dyn FnOnce() + Send + Sync>>,
    pub admission: Option<OutputAdmission>,
}

pub(crate) struct OutputAdmission {
    pub allow: Box<dyn FnOnce() -> bool + Send + Sync>,
    pub result: tokio::sync::oneshot::Sender<bool>,
}

impl std::fmt::Debug for OutputChunk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutputChunk")
            .field("bytes", &self.bytes)
            .field("end", &self.end)
            .field("terminal", &self.terminal)
            .field("unit_end", &self.unit_end)
            .finish_non_exhaustive()
    }
}

impl OutputChunk {
    pub(crate) fn complete(bytes: Bytes, terminal: bool) -> Self {
        Self {
            bytes,
            end: true,
            terminal,
            unit_end: true,
            accepted: None,
            delivered: None,
            admission: None,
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
    /// Decide whole-envelope eligibility before mapping or touching lifecycle
    /// state. First-byte admission is checked again when its first frame starts.
    pub(crate) async fn admit_unit(
        &self,
        allow: impl FnOnce() -> bool + Send + Sync + 'static,
    ) -> io::Result<bool> {
        let (result, admission) = tokio::sync::oneshot::channel();
        self.send(OutputChunk {
            bytes: Bytes::new(),
            end: false,
            terminal: false,
            unit_end: false,
            accepted: None,
            delivered: None,
            admission: Some(OutputAdmission {
                allow: Box::new(allow),
                result,
            }),
        })
        .await?;
        admission.await.map_err(|_| disconnected())
    }

    /// Admit at the first delivered byte, not while serializing ahead of HTTP.
    /// Once started, a frame finishes even if cancellation arrives mid-event.
    // qual:allow(dry, boilerplate) reason: "First chunk carries admission; final delimiter carries delivery completion. Explicit flags keep those boundaries auditable."
    pub(crate) async fn framed_checked(
        &self,
        bytes: Bytes,
        terminal: bool,
        unit_end: bool,
        allow: impl FnOnce() -> bool + Send + Sync + 'static,
        delivered: impl FnOnce() + Send + Sync + 'static,
    ) -> io::Result<bool> {
        let body = bytes
            .strip_suffix(b"\n\n")
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Incomplete SSE frame"))?;
        let first = body.len().min(self.chunk_bytes);
        let (result, admission) = tokio::sync::oneshot::channel();
        self.send(OutputChunk {
            bytes: Bytes::copy_from_slice(&body[..first]),
            end: false,
            terminal: false,
            unit_end: false,
            accepted: None,
            delivered: None,
            admission: Some(OutputAdmission {
                allow: Box::new(allow),
                result,
            }),
        })
        .await?;
        if !admission.await.map_err(|_| disconnected())? {
            return Ok(false);
        }
        self.raw(&body[first..]).await?;
        self.raw(b"\n").await?;
        self.send(OutputChunk {
            bytes: Bytes::from_static(b"\n"),
            end: true,
            terminal,
            unit_end,
            accepted: None,
            delivered: Some(Box::new(delivered)),
            admission: None,
        })
        .await?;
        Ok(true)
    }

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
                delivered: None,
                admission: None,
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
            delivered: None,
            admission: None,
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
            delivered: None,
            admission: None,
        })
        .await
    }

    pub(crate) async fn framed_on_delivery(
        &self,
        bytes: Bytes,
        terminal: bool,
        unit_end: bool,
        delivered: impl FnOnce() + Send + Sync + 'static,
    ) -> io::Result<()> {
        let body = bytes
            .strip_suffix(b"\n\n")
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Incomplete SSE frame"))?;
        self.raw(body).await?;
        self.raw(b"\n").await?;
        self.send(OutputChunk {
            bytes: Bytes::from_static(b"\n"),
            end: true,
            terminal,
            unit_end,
            accepted: None,
            delivered: Some(Box::new(delivered)),
            admission: None,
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
            delivered: None,
            admission: None,
        })
        .await
    }

    /// Materialized AG-UI replacements may carry an internal atomic unit.
    /// Ordinary events retain the streaming serializer and its memory bounds.
    pub(crate) async fn ag_ui_event(
        &self,
        event: ag_ui_core::event::Event,
        terminal: bool,
        unit_end: bool,
    ) -> io::Result<()> {
        if matches!(&event, ag_ui_core::event::Event::MessagesSnapshot(snapshot) if snapshot.base.raw_event.as_ref().is_some_and(|raw| raw.get(crate::transcript_snapshot::RAW_SNAPSHOT_UNIT).is_some()))
        {
            let frames = crate::ag_ui_events::frame_event(&event).map_err(io::Error::other)?;
            self.framed(frames.into(), terminal, unit_end).await
        } else {
            self.event(event, terminal, unit_end).await
        }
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
        producer::report_queue(&self.tx, chunk.bytes.len(), self.chunk_bytes);
        self.tx.send(Ok(chunk)).await.map_err(|_| disconnected())
    }
}

fn disconnected() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "SSE response dropped")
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

pub(crate) use response::response;
mod response;

#[cfg(test)]
mod tests;
