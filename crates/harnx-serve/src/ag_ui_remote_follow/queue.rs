//! Credits cover a whole envelope through mapping and delivery. No fragment
//! admission and no task per blocked send. Oversized items acquire all credits.

use harnx_runtime::nats_event_sink::AdvisoryEnvelope;
use std::{
    io,
    sync::{Arc, Mutex},
};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore};

pub(super) const ENVELOPE_BYTES: usize = 256 * 1024;
pub(super) const ENVELOPE_COUNT: usize = 256;

#[derive(Clone)]
pub(super) struct Credits {
    bytes: Arc<Semaphore>,
    count: Arc<Semaphore>,
    usage: Arc<Mutex<Usage>>,
    released: Arc<Notify>,
}

impl Default for Credits {
    fn default() -> Self {
        Self {
            bytes: Arc::new(Semaphore::new(ENVELOPE_BYTES)),
            count: Arc::new(Semaphore::new(ENVELOPE_COUNT)),
            usage: Default::default(),
            released: Default::default(),
        }
    }
}

pub(super) struct Credit {
    _bytes: OwnedSemaphorePermit,
    _count: OwnedSemaphorePermit,
    bytes: usize,
    oversized: bool,
    usage: Arc<Mutex<Usage>>,
    released: Arc<Notify>,
}

#[derive(Default)]
struct Usage {
    bytes: usize,
    count: usize,
    oversized: usize,
}

impl Drop for Credit {
    fn drop(&mut self) {
        let mut usage = self.usage.lock().expect("remote queue accounting");
        usage.bytes -= self.bytes;
        usage.count -= 1;
        usage.oversized -= usize::from(self.oversized);
        self.released.notify_one();
    }
}

pub(super) struct Envelope {
    pub advisory: AdvisoryEnvelope,
    pub ordinal: u64,
    pub _credit: Credit,
}

impl Credits {
    // qual:allow(complexity, error_handling) reason: "Poisoned delivery or credit state is fatal; never continue with a partially changed output fence."
    pub fn accepts_intake(&self) -> bool {
        self.usage
            .lock()
            .expect("remote queue accounting")
            .oversized
            == 0
    }

    pub async fn released(&self) {
        self.released.notified().await;
    }

    #[cfg(test)]
    pub fn used(&self) -> (usize, usize) {
        let usage = self.usage.lock().expect("remote queue accounting");
        (usage.bytes, usage.count)
    }

    /// A single oversized item waits for the entire budget, not impossible
    /// credit. Holding all credit makes it exclusive until its writer finishes.
    // qual:allow(complexity, error_handling) reason: "Poisoned delivery or credit state is fatal; never continue with a partially changed output fence."
    pub async fn acquire(&self, bytes: usize) -> Credit {
        let original_bytes = bytes;
        let count = self
            .count
            .clone()
            .acquire_owned()
            .await
            .expect("open count credits");
        let bytes = self
            .bytes
            .clone()
            .acquire_many_owned(bytes.min(ENVELOPE_BYTES) as u32)
            .await
            .expect("open byte credits");
        let oversized = original_bytes > ENVELOPE_BYTES;
        let charged = original_bytes.min(ENVELOPE_BYTES);
        let mut usage = self.usage.lock().expect("remote queue accounting");
        usage.bytes += charged;
        usage.count += 1;
        usage.oversized += usize::from(oversized);
        assert!(
            usage.bytes <= ENVELOPE_BYTES && usage.count <= ENVELOPE_COUNT && usage.oversized <= 1
        );
        log::debug!(target: "harnx_observer_resources", "observer_resource queue_bytes={} queue_count={} oversized={} envelope_bytes={original_bytes} byte_limit={ENVELOPE_BYTES} count_limit={ENVELOPE_COUNT}", usage.bytes, usage.count, usage.oversized);
        Credit {
            _bytes: bytes,
            _count: count,
            bytes: charged,
            oversized,
            usage: self.usage.clone(),
            released: self.released.clone(),
        }
    }
}

struct Counter(usize);
impl io::Write for Counter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 += bytes.len();
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Serialized owned payload plus envelope storage, without a counting copy.
/// Allocator overhead and the one pending intake item are reported separately.
pub(super) fn bytes(envelope: &AdvisoryEnvelope) -> anyhow::Result<usize> {
    let mut counter = Counter(std::mem::size_of::<AdvisoryEnvelope>());
    serde_json::to_writer(&mut counter, envelope)?;
    Ok(counter.0)
}
