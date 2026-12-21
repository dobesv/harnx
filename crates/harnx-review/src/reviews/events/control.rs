// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::error::{Error, Result};
use std::sync::Arc;
use tokio::sync::{watch, OwnedSemaphorePermit, Semaphore};

/// Replica-local bounds and shutdown for long-lived authenticated response bodies.
pub struct ReviewEvents {
    permits: Arc<Semaphore>,
    stopping: watch::Sender<bool>,
}
impl ReviewEvents {
    pub(in crate::reviews) fn new(limit: usize) -> Self {
        Self {
            permits: Arc::new(Semaphore::new(limit)),
            stopping: watch::channel(false).0,
        }
    }
    /// Call before waiting for HTTP graceful shutdown; otherwise open SSE bodies keep it alive.
    pub fn stop(&self) {
        self.stopping.send_replace(true);
        self.permits.close();
    }
    pub(super) fn acquire(&self) -> Result<OwnedSemaphorePermit> {
        self.permits.clone().try_acquire_owned().map_err(|_| {
            Error::new(
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                "busy",
                "review stream limit exceeded",
            )
        })
    }
    pub(super) fn subscribe(&self) -> watch::Receiver<bool> {
        self.stopping.subscribe()
    }
}
