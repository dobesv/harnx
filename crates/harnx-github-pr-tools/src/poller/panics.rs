// SPDX-License-Identifier: MIT OR Apache-2.0

//! What the poller does when one watch's poll panics.

use super::Poller;
use crate::watch::clock::later;
use anyhow::Result;
use harnx_blob_store::pr_watches::{PrWatch, StoredPrWatch};
use std::any::Any;

impl Poller {
    /// Push a watch whose poll panicked back by the active interval and note why. The
    /// other watches of the wake still run, and a record that panics every time is
    /// fetched once per active interval instead of on every wake (a batch it staged is
    /// still retried each wake, as after a failed delivery). Best effort: if the
    /// record changes again meanwhile, it stays as it is.
    pub(super) async fn defer_after_panic(&self, stored: StoredPrWatch, message: &str) {
        let key = stored.watch.key();
        if let Err(error) = self.try_defer_after_panic(&stored.watch, message).await {
            log::warn!("PR watch {key}: deferring after a panic: {error:#}");
        }
    }

    async fn try_defer_after_panic(&self, polled: &PrWatch, message: &str) -> Result<()> {
        // The poll may have written the record before it panicked (staging a batch,
        // say), so defer the record as it is now, keeping whatever it staged.
        let Some(current) = self
            .deps
            .watches
            .get(
                &polled.storage_key,
                &polled.owner,
                &polled.repo,
                polled.number,
            )
            .await?
        else {
            return Ok(());
        };
        let mut watch = current.watch;
        watch.last_error = Some(format!("poll failed unexpectedly: {message}"));
        watch.next_poll_at = later(self.deps.clock.now(), self.deps.settings.active);
        self.update(&watch, current.revision).await?;
        Ok(())
    }
}

/// The text of a panic payload, for the log.
// qual:allow(coupling, deh) reason: "panic payloads are `Box<dyn Any>`; downcasting to `&str`/`String` is the only way to recover a message."
pub(super) fn message(panic: &(dyn Any + Send)) -> String {
    panic
        .downcast_ref::<&str>()
        .map(|message| (*message).to_owned())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown panic payload".to_owned())
}
