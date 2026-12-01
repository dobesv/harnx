//! Unwind-safe ownership of a CLI and its separately grouped broker children.

use anyhow::{Context, Result};
use harnx::test_utils::interrupt::{send_sigint, GatedNats};
use std::ops::{Deref, DerefMut};
use std::process::Child;
use std::time::{Duration, Instant};

pub(super) struct ChildOwner<'a> {
    child: Child,
    // Borrowing the fixture keeps its wrapper/ports/gate alive until cleanup.
    gate: Option<&'a GatedNats>,
    shutdown_complete: bool,
}

impl<'a> ChildOwner<'a> {
    pub(super) fn new(child: Child, gate: Option<&'a GatedNats>) -> Self {
        Self {
            child,
            gate,
            shutdown_complete: false,
        }
    }

    pub(super) fn shutdown(&mut self, grace: Duration) -> Result<()> {
        if self.shutdown_complete {
            return Ok(());
        }
        if self.child.try_wait()?.is_none() {
            let _ = send_sigint(&self.child);
            if !self.wait_until_exit(grace)? {
                // Give the still-live CLI a chance to reap its broker before
                // escalating the CLI itself (especially important on macOS).
                self.signal_brokers(libc::SIGTERM);
                if !self.wait_until_exit(grace)? {
                    self.signal_brokers(libc::SIGKILL);
                    self.child.kill().context("kill unresponsive CLI")?;
                    self.child.wait().context("reap unresponsive CLI")?;
                }
            }
        }
        self.signal_brokers(libc::SIGKILL);
        let deadline = Instant::now() + Duration::from_secs(30);
        while self.broker_pids().iter().any(|pid| process_exists(*pid)) {
            anyhow::ensure!(
                Instant::now() < deadline,
                "CLI broker was not reaped before fixture cleanup"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        self.shutdown_complete = true;
        Ok(())
    }

    fn broker_pids(&self) -> Vec<u32> {
        self.gate
            .map(|gate| gate.children_of(self.child.id()))
            .unwrap_or_default()
    }

    // qual:allow(complexity, unsafe) reason: "getpgid verifies broker group ownership before signaling the separately grouped fixture children"
    fn signal_brokers(&self, signal: libc::c_int) {
        for pid in self.broker_pids() {
            // The production child manager makes each broker a group leader.
            // SAFETY: positive recorded PIDs only; verify the group before
            // signaling it so the test's own process group is never targeted.
            if pid > 1 && unsafe { libc::getpgid(pid as libc::pid_t) } == pid as libc::pid_t {
                unsafe {
                    libc::kill(-(pid as libc::pid_t), signal);
                }
            }
        }
    }

    fn wait_until_exit(&mut self, budget: Duration) -> Result<bool> {
        let deadline = Instant::now() + budget;
        loop {
            if self.child.try_wait()?.is_some() {
                return Ok(true);
            }
            if Instant::now() >= deadline {
                return Ok(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Deref for ChildOwner<'_> {
    type Target = Child;
    fn deref(&self) -> &Child {
        &self.child
    }
}

impl DerefMut for ChildOwner<'_> {
    fn deref_mut(&mut self) -> &mut Child {
        &mut self.child
    }
}

impl Drop for ChildOwner<'_> {
    fn drop(&mut self) {
        if let Err(error) = self.shutdown(Duration::from_secs(30)) {
            eprintln!("patient CLI fixture cleanup failed: {error:#}");
            self.signal_brokers(libc::SIGKILL);
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

// qual:allow(complexity, unsafe) reason: "signal 0 is the portable Unix process-existence probe, including zombies"
fn process_exists(pid: u32) -> bool {
    // SAFETY: signal 0 probes existence without changing the process.
    unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
}
