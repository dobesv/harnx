// SPDX-License-Identifier: MIT OR Apache-2.0

//! Service side of the git supervisor in `supervise.rs`.

use crate::error::{Error, Result};
use std::time::Duration;
use tokio::process::Command;

pub(super) const SUPERVISE_ENV: &str = "HARNX_REVIEW_SUPERVISE";
/// Exit status when the deadline ended git, mirroring GNU `timeout`.
pub(super) const TIMED_OUT: i32 = 124;
/// The service waits this much past the supervisor's deadline, covering its kill grace.
pub(super) const SERVICE_MARGIN: Duration =
    Duration::from_millis(crate::policy::GIT_KILL_GRACE_MILLIS + 3_000);

/// Starts the supervisor in its own process group, so terminal signals aimed at the service
/// don't reach it, and lets it inherit `locks`.
#[cfg(unix)]
// qual:allow(unsafe) — pre_exec clears FD_CLOEXEC on the lock descriptors in the forked child; fcntl is async-signal-safe and allocates nothing.
pub(super) fn spawn(
    mut command: Command,
    locks: &[&std::fs::File],
) -> Result<tokio::process::Child> {
    use std::os::fd::AsRawFd;
    let fds: Vec<i32> = locks.iter().map(|file| file.as_raw_fd()).collect();
    command.process_group(0);
    // SAFETY: the closure runs between fork and exec and only calls fcntl on descriptors the
    // parent keeps open for the whole spawn.
    unsafe {
        command.pre_exec(move || {
            for fd in &fds {
                let flags = libc::fcntl(*fd, libc::F_GETFD);
                if flags < 0 || libc::fcntl(*fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    command.spawn().map_err(|_| Error::internal())
}

#[cfg(not(unix))]
pub(super) fn spawn(_: Command, _: &[&std::fs::File]) -> Result<tokio::process::Child> {
    Err(Error::internal())
}

/// Asks the supervisor to end git's process group; it exits once the group is gone.
#[cfg(unix)]
// qual:allow(unsafe) — kill(2) with SIGTERM on the supervisor's own pid.
pub(super) fn terminate(pid: u32) {
    if let Ok(pid) = i32::try_from(pid) {
        // SAFETY: kill has no memory effects.
        unsafe {
            libc::kill(pid, libc::SIGTERM);
        }
    }
}

#[cfg(not(unix))]
pub(super) fn terminate(_: u32) {}
