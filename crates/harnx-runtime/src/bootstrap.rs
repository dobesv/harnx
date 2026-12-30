//! Shared startup helpers used by the `harnx`, `harnx-serve`, and
//! server binaries — logger init, env-file loading, etc.
//! Extracted from `harnx/src/main.rs` so the thin-wrapper bins don't
//! have to duplicate the boilerplate.

use anyhow::Result;
use harnx_core::logging::{self, LogSink};

/// Install the process-wide logger and stamp the startup banner.
///
/// Everything about *where* the records go lives in [`harnx_core::logging`];
/// this wrapper adds the banner.
pub fn setup_logger(sink: LogSink) -> Result<()> {
    let settings = logging::init(sink)?;
    // Stamp every process's startup so a shared log can be attributed per-PID
    // and so the running version is verifiable: a log with no lines from a
    // new feature could mean an old binary. Emitted after init so it lands in
    // the log itself.
    //
    // The banner names the release version and not the git commit. A commit
    // stamp has to be refreshed whenever the checked-out commit moves, and
    // refreshing it recompiled this crate and every crate that depends on it
    // on each commit and branch switch.
    log::info!(
        "harnx start: v{} pid={} level={} log={}",
        env!("CARGO_PKG_VERSION"),
        std::process::id(),
        settings.level,
        settings.dest_display(),
    );
    Ok(())
}
