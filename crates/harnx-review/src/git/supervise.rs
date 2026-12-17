// SPDX-License-Identifier: MIT OR Apache-2.0

//! Deadline supervisor for write-capable git commands.
//!
//! A cache writer runs git as `harnx-review git …` with `HARNX_REVIEW_SUPERVISE=<millis>`. This
//! small process starts git in a new process group and outlives the service: if the service is
//! killed, the supervisor still ends the whole git tree by the deadline (SIGTERM, a short grace,
//! then SIGKILL to the group), and also after git exits, for stray children. It exits only once
//! the group is gone. The service's lock files are inherited by the supervisor and by git, so
//! no other process can take the repository's write lock while any of them is alive.
//!
//! SIGTERM, SIGINT or SIGHUP from the service ends the tree at once. The supervisor never uses
//! `PR_SET_PDEATHSIG`: dying with the service would leave git running unbounded.

use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::supervised::{SUPERVISE_ENV, TIMED_OUT};
/// Exit status when git could not be started, as a shell reports a missing command.
const NOT_STARTED: i32 = 127;
const STOPPED: i32 = 143;
const POLL: Duration = Duration::from_millis(20);

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn request_stop(_: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

/// Runs the supervisor when `HARNX_REVIEW_SUPERVISE` is set. Call before anything else in
/// `main`, ahead of the askpass helper, whose variable git's environment also carries.
pub fn supervise() -> Option<ExitCode> {
    let millis = std::env::var_os(SUPERVISE_ENV)?;
    let Some(deadline) = millis.to_str().and_then(|value| value.parse::<u64>().ok()) else {
        return Some(ExitCode::FAILURE);
    };
    let mut args = std::env::args_os().skip(1);
    let Some(program) = args.next() else {
        return Some(ExitCode::FAILURE);
    };
    let grace = Duration::from_millis(crate::policy::GIT_KILL_GRACE_MILLIS);
    let code = run(
        program,
        args.collect(),
        Duration::from_millis(deadline),
        grace,
    );
    Some(ExitCode::from(u8::try_from(code).unwrap_or(1)))
}

// qual:allow(unsafe) — installs async-signal-safe handlers and asks Linux to make this process the subreaper of git's orphans; both are plain libc calls with no memory effects.
fn prepare_signals() {
    // SAFETY: the handler only stores to an atomic, which is async-signal-safe.
    unsafe {
        for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            libc::signal(
                signal,
                request_stop as extern "C" fn(libc::c_int) as libc::sighandler_t,
            );
        }
    }
    // Orphaned git helpers reparent here, so they can be reaped and the group can empty.
    #[cfg(target_os = "linux")]
    // SAFETY: PR_SET_CHILD_SUBREAPER takes an integer flag and touches no memory.
    unsafe {
        libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0);
    }
}

fn run(
    program: std::ffi::OsString,
    args: Vec<std::ffi::OsString>,
    deadline: Duration,
    grace: Duration,
) -> i32 {
    use std::os::unix::process::CommandExt;
    prepare_signals();
    let started = Instant::now();
    let mut child = match std::process::Command::new(program)
        .args(args)
        .env_remove(SUPERVISE_ENV)
        .process_group(0)
        .spawn()
    {
        Ok(child) => child,
        Err(_) => return NOT_STARTED,
    };
    let Ok(group) = i32::try_from(child.id()) else {
        return 1;
    };
    let code = loop {
        if STOP.load(Ordering::SeqCst) {
            signal_group(group, libc::SIGKILL);
            break STOPPED;
        }
        if started.elapsed() >= deadline {
            signal_group(group, libc::SIGTERM);
            let terminated = Instant::now();
            while terminated.elapsed() < grace && group_alive(group) {
                reap_any();
                std::thread::sleep(POLL);
            }
            signal_group(group, libc::SIGKILL);
            break TIMED_OUT;
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                // Git is gone; helpers it left in the group must not outlive the locks.
                signal_group(group, libc::SIGKILL);
                break status.code().unwrap_or(1);
            }
            Ok(None) => std::thread::sleep(POLL),
            Err(_) => {
                signal_group(group, libc::SIGKILL);
                break 1;
            }
        }
    };
    let _ = child.try_wait();
    while group_alive(group) {
        signal_group(group, libc::SIGKILL);
        reap_any();
        std::thread::sleep(POLL);
    }
    reap_any();
    code
}

// qual:allow(unsafe) — kill(2) on a process group id this supervisor created.
fn signal_group(group: i32, signal: i32) {
    // SAFETY: kill has no memory effects; a negative pid addresses the group.
    unsafe {
        libc::kill(-group, signal);
    }
}

// qual:allow(unsafe) — kill(2) with signal 0 only probes whether the group still exists.
fn group_alive(group: i32) -> bool {
    // SAFETY: signal 0 performs only the existence and permission check.
    // Only success counts: members this user can't signal couldn't hold our locks anyway.
    unsafe { libc::kill(-group, 0) == 0 }
}

// qual:allow(unsafe) — waitpid(2) with WNOHANG on any child, to reap git and adopted orphans.
fn reap_any() {
    loop {
        let mut status = 0;
        // SAFETY: status points to a live local integer.
        let pid = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) };
        if pid <= 0 {
            return;
        }
    }
}
