use super::{io, mpsc, OutputChunk, Pin, Stream};
use std::task::{Context, Poll};

pub(super) struct ProducerStream {
    pub(super) rx: mpsc::Receiver<io::Result<OutputChunk>>,
    pub(super) producer: tokio::task::JoinHandle<()>,
    pub(super) finished: bool,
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

/// Occupancy is sampled before each send; bytes are a conservative capacity
/// bound, not exact allocator ownership. One pending chunk stays outside it.
pub(super) fn report_queue(
    tx: &mpsc::Sender<io::Result<OutputChunk>>,
    bytes: usize,
    chunk_limit: usize,
) {
    log::debug!(target: "harnx_observer_resources", "observer_resource output_chunk_bytes={bytes} output_chunk_limit={chunk_limit} output_occupied_slots={} output_slot_limit={} output_queue_bound_bytes={}", tx.max_capacity() - tx.capacity(), tx.max_capacity(), tx.max_capacity() * chunk_limit);
}
