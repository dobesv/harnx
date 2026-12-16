//! Stderr writes made outside `CliAgentEventSink`.
//!
//! The one-shot CLI rewrites repeated progress lines in place by moving the
//! cursor up and clearing to the end of the screen (see
//! `cli_event_sink::progress_line`). Anything else written to stderr since
//! the last progress line would be erased. Code that writes to stderr
//! without the sink, such as the broker notice thread
//! (`broker_notice_stderr`), wraps the write in [`write_external_stderr`]. It
//! counts the write, and the sink starts a new line when the count moved
//! since its last progress line.
//!
//! The crate builds this module into both the library and the binary, so
//! each has its own counter. That's harmless: the binary's sink and broker
//! notices share the binary's copy, and the library has no broker notices.

use std::sync::{Mutex, MutexGuard, PoisonError};

/// Counts stderr writes made outside `CliAgentEventSink`, so a progress line
/// never rewrites over them. The sink holds the lock while it decides on a
/// rewrite and prints the line, so a counted write can't land in between.
pub struct ExternalStderr(Mutex<u64>);

impl ExternalStderr {
    pub const fn new() -> Self {
        Self(Mutex::new(0))
    }

    /// Run `write` under the lock, and count it. See [`write_external_stderr`]
    /// for what `write` may do.
    pub fn write<R>(&self, write: impl FnOnce() -> R) -> R {
        let mut count = self.guard();
        *count = count.wrapping_add(1);
        write()
    }

    /// Hold the lock, which keeps counted writes out, and read the count.
    pub fn guard(&self) -> MutexGuard<'_, u64> {
        // The count stays valid even if a writer panicked.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether someone holds the lock right now.
    #[cfg(test)]
    pub(crate) fn is_held(&self) -> bool {
        matches!(self.0.try_lock(), Err(std::sync::TryLockError::WouldBlock))
    }
}

impl Default for ExternalStderr {
    fn default() -> Self {
        Self::new()
    }
}

static EXTERNAL_STDERR: ExternalStderr = ExternalStderr::new();

/// The process-wide count used by the CLI sink and [`write_external_stderr`].
pub fn external_stderr() -> &'static ExternalStderr {
    &EXTERNAL_STDERR
}

/// Write to stderr outside `CliAgentEventSink` without a later progress line
/// rewrite erasing the output. Use for any stderr output that can happen
/// while a one-shot turn runs.
///
/// `write` runs under a process-wide lock that isn't reentrant, and the sink
/// waits on it before printing a progress line. Keep it to one short write
/// straight to stderr: don't print through the sink, log through anything
/// that might, or call `write_external_stderr` again, since those deadlock.
pub fn write_external_stderr<R>(write: impl FnOnce() -> R) -> R {
    EXTERNAL_STDERR.write(write)
}
