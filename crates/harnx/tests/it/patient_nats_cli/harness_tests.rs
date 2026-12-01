//! Regression coverage for terminal collection and failure-path ownership.

use super::{pipes_for, spawn_subcommand_piped, ChildOwner, GatedNats, OutputPump, NOTICE_SEAM_MS};
use anyhow::{Context, Result};
use harnx::test_utils::interrupt::{assert_process_reaped, wait_for_exit, write_minimal_config};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const BUDGET: Duration = Duration::from_secs(60);

struct HeldReader<R> {
    inner: R,
    release: Receiver<()>,
    started: Option<Sender<()>>,
}

impl<R: AsRawFd> AsRawFd for HeldReader<R> {
    fn as_raw_fd(&self) -> RawFd {
        self.inner.as_raw_fd()
    }
}

impl<R: Read> Read for HeldReader<R> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        if let Some(started) = self.started.take() {
            let _ = started.send(());
            self.release
                .recv_timeout(BUDGET)
                .map_err(io::Error::other)?;
        }
        self.inner.read(bytes)
    }
}

fn held_pump<R: Read + AsRawFd + Send + 'static>(
    pipe: R,
) -> Result<(OutputPump, Sender<()>, Receiver<()>)> {
    let (release, wait) = mpsc::channel();
    let (started, ready) = mpsc::channel();
    let pump = OutputPump::start(HeldReader {
        inner: pipe,
        release: wait,
        started: Some(started),
    })?;
    Ok((pump, release, ready))
}

#[test]
fn terminal_collection_keeps_delivery_delayed_past_child_exit() -> Result<()> {
    let child = Command::new("/bin/sh")
        .args([
            "-c",
            "printf 'terminal stdout\\r\\nlast fragment'; printf 'terminal stderr\\n' >&2",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut child = ChildOwner::new(child, None);
    let (mut stdout, release_stdout, stdout_started) =
        held_pump(child.stdout.take().context("stdout")?)?;
    // Release guards drop before their corresponding pumps on any failure.
    let release_stdout = scopeguard::guard(release_stdout, |release| {
        let _ = release.send(());
    });
    let (mut stderr, release_stderr, stderr_started) =
        held_pump(child.stderr.take().context("stderr")?)?;
    let release_stderr = scopeguard::guard(release_stderr, |release| {
        let _ = release.send(());
    });
    assert!(wait_for_exit(&mut child, BUDGET)?.success());
    stdout_started.recv_timeout(BUDGET)?;
    stderr_started.recv_timeout(BUDGET)?;
    assert!(stdout.drain()?.is_empty());
    assert!(stderr.drain()?.is_empty());
    let (collecting, started) = mpsc::channel();
    let collector = std::thread::spawn(move || -> Result<_> {
        collecting.send(())?;
        Ok((stdout.finish()?, stderr.finish()?))
    });
    started.recv_timeout(BUDGET)?;
    release_stdout.send(())?;
    release_stderr.send(())?;
    let (stdout, stderr) = collector.join().expect("collector should not panic")?;
    assert_eq!(stdout, ["terminal stdout", "last fragment"]);
    assert_eq!(stderr, ["terminal stderr"]);
    Ok(())
}

#[test]
fn terminal_collection_is_bounded_when_another_process_holds_a_partial_line() -> Result<()> {
    let (reader, writer) = io::pipe()?;
    let child = Command::new("/bin/sh")
        .args([
            "-c",
            "printf partial; printf 'ready\\n' >&2; exec sleep 300",
        ])
        .stdout(Stdio::from(writer))
        .stderr(Stdio::piped())
        .spawn()?;
    let mut child = ChildOwner::new(child, None);
    let mut pump = OutputPump::start(reader)?;
    let mut stderr = OutputPump::start(child.stderr.take().context("stderr")?)?;
    stderr.wait_for_line("ready", BUDGET)?;
    let error = pump
        .finish_with_budget(Duration::from_millis(100))
        .unwrap_err();
    assert!(error.to_string().contains("did not reach EOF"), "{error:#}");
    child.shutdown(Duration::ZERO)?;
    stderr.finish()?;
    assert_process_reaped(child.id());
    Ok(())
}

fn stubborn_child() -> Result<super::ChildPipes<'static>> {
    let child = Command::new("/bin/sh")
        .args(["-c", "trap '' INT; printf 'ready\\n'; exec sleep 300"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let pipes = pipes_for(child, None)?;
    pipes.stdout.wait_for_line("ready", BUDGET)?;
    Ok(pipes)
}

fn assert_already_waited(pid: u32) {
    assert_process_reaped(pid);
    // SAFETY: WNOHANG only probes this recorded child; null status is allowed.
    assert_eq!(
        unsafe { libc::waitpid(pid as libc::pid_t, std::ptr::null_mut(), libc::WNOHANG) },
        -1
    );
    assert_eq!(
        io::Error::last_os_error().raw_os_error(),
        Some(libc::ECHILD)
    );
}

#[test]
fn shared_exit_timeout_kills_and_reaps_the_child() -> Result<()> {
    let mut pipes = stubborn_child()?;
    let pid = pipes.child.id();
    assert!(wait_for_exit(&mut pipes.child, Duration::ZERO).is_err());
    assert_eq!(
        pipes.child.try_wait()?.context("reaped status")?.signal(),
        Some(libc::SIGKILL)
    );
    assert_already_waited(pid);
    Ok(())
}

#[test]
fn cleanup_escalates_when_the_child_ignores_sigint() -> Result<()> {
    let mut pipes = stubborn_child()?;
    let pid = pipes.child.id();
    pipes.child.shutdown(Duration::ZERO)?;
    assert_eq!(
        pipes.child.try_wait()?.context("reaped status")?.signal(),
        Some(libc::SIGKILL)
    );
    assert_already_waited(pid);
    Ok(())
}

fn fail_before_notice(panic: bool) -> Result<()> {
    let Some(gate) = GatedNats::new()? else {
        return Ok(());
    };
    let directory = tempfile::tempdir()?;
    let paths = write_minimal_config(directory.path(), "http://127.0.0.1:1/v1")?;
    let mut recorded = None;
    let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<()> {
        let pipes = spawn_subcommand_piped(
            &gate,
            &paths,
            &["list", "sessions"],
            &gate.child_env(NOTICE_SEAM_MS),
        )?;
        let broker = gate.started(0)?;
        recorded = Some((pipes.child.id(), broker));
        assert_eq!(gate.children_of(pipes.child.id()), [broker]);
        if panic {
            panic!("injected assertion before notice or SIGINT");
        }
        pipes
            .stderr
            .wait_for_line("deliberately absent notice", Duration::ZERO)?;
        anyhow::bail!("unreachable after failed notice")
    }));
    match failed {
        Err(_) => assert!(panic),
        Ok(error) => {
            assert!(!panic);
            assert!(error.is_err());
        }
    }
    let (cli, broker) =
        recorded.context("CLI and broker must have started before the injected failure")?;
    assert_already_waited(cli);
    assert_process_reaped(broker);
    assert!(paths.harnx_data_dir.exists());
    assert!(
        gate.wrapper().exists(),
        "fixture must still exist after process cleanup"
    );
    directory.close()?;
    Ok(())
}

#[test]
fn early_notice_error_reaps_cli_and_broker_before_fixture_removal() -> Result<()> {
    fail_before_notice(false)
}

#[test]
fn early_assertion_reaps_cli_and_broker_before_fixture_removal() -> Result<()> {
    fail_before_notice(true)
}

#[test]
fn cleanup_does_not_stop_another_clis_broker_in_the_same_fixture() -> Result<()> {
    let Some(gate) = GatedNats::new()? else {
        return Ok(());
    };
    let first_dir = tempfile::tempdir()?;
    let second_dir = tempfile::tempdir()?;
    let first_paths = write_minimal_config(first_dir.path(), "http://127.0.0.1:1/v1")?;
    let second_paths = write_minimal_config(second_dir.path(), "http://127.0.0.1:1/v1")?;
    let first = spawn_subcommand_piped(
        &gate,
        &first_paths,
        &["list", "sessions"],
        &gate.child_env(NOTICE_SEAM_MS),
    )?;
    let first_broker = gate.started(0)?;
    let mut second = spawn_subcommand_piped(
        &gate,
        &second_paths,
        &["list", "sessions"],
        &gate.child_env(NOTICE_SEAM_MS),
    )?;
    let second_broker = gate.started(1)?;
    drop(first);
    assert_process_reaped(first_broker);
    assert!(
        second.child.try_wait()?.is_none(),
        "unrelated CLI must still be waiting"
    );
    // SAFETY: signal 0 only checks the second broker is still alive.
    assert_eq!(unsafe { libc::kill(second_broker as libc::pid_t, 0) }, 0);
    drop(second);
    assert_process_reaped(second_broker);
    Ok(())
}

/// Reap mock broker exits concurrently so the CLI guard's existence probe
/// can observe disappearance even though this test is their actual parent.
struct GroupedProcess {
    pid: u32,
    child: Arc<Mutex<std::process::Child>>,
    reaper: Option<std::thread::JoinHandle<io::Result<std::process::ExitStatus>>>,
}

impl GroupedProcess {
    fn spawn() -> Result<Self> {
        let child = Command::new("/bin/sleep")
            .arg("300")
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let pid = child.id();
        let child = Arc::new(Mutex::new(child));
        let waiting_child = child.clone();
        Ok(Self {
            pid,
            child,
            reaper: Some(std::thread::spawn(move || loop {
                let status = waiting_child
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner())
                    .try_wait()?;
                if let Some(status) = status {
                    return Ok(status);
                }
                std::thread::sleep(Duration::from_millis(10));
            })),
        })
    }

    fn assert_running(&self) {
        // SAFETY: signal 0 probes this fixture's recorded process only.
        assert_eq!(
            unsafe { libc::kill(self.pid as libc::pid_t, 0) },
            0,
            "mock broker must remain alive until fallback cleanup is invoked"
        );
    }
}

impl Drop for GroupedProcess {
    fn drop(&mut self) {
        if let Some(reaper) = self.reaper.take() {
            {
                // Reaping and cleanup share this lock: the PID cannot be
                // recycled between the exit check and signaling this child.
                let mut child = self
                    .child
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner());
                if !matches!(child.try_wait(), Ok(Some(_))) {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
            let _ = reaper.join();
        }
    }
}

fn record_mock_broker(gate: &GatedNats, cli: u32, broker: u32) -> Result<()> {
    let wrapper = gate.wrapper();
    let root = wrapper.parent().context("fixture directory")?;
    let mut parents = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(root.join("parents"))?;
    writeln!(parents, "{cli} {broker}")?;
    Ok(())
}

#[test]
fn terminal_collection_keeps_fallback_armed_without_hiding_a_broker_leak() -> Result<()> {
    let Some(gate) = GatedNats::new()? else {
        return Ok(());
    };
    let broker = GroupedProcess::spawn()?;
    let child = Command::new("/bin/sh")
        .args(["-c", "exit 0"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut pipes = pipes_for(child, Some(&gate))?;
    record_mock_broker(&gate, pipes.child.id(), broker.pid)?;
    let (status, _, _) = pipes.wait_and_collect(BUDGET)?;
    assert!(status.success());
    assert_already_waited(pipes.child.id());
    // Model broken production cleanup: assertions must still see this leak.
    broker.assert_running();
    drop(pipes);
    assert_process_reaped(broker.pid);
    Ok(())
}

#[test]
fn completed_shutdown_never_signals_recorded_broker_pids_again() -> Result<()> {
    let Some(gate) = GatedNats::new()? else {
        return Ok(());
    };
    let child = Command::new("/bin/sh").args(["-c", "exit 0"]).spawn()?;
    let mut owner = ChildOwner::new(child, Some(&gate));
    wait_for_exit(&mut owner, BUDGET)?;
    owner.shutdown(Duration::ZERO)?;
    let unrelated = GroupedProcess::spawn()?;
    // Substitute a live fixture PID for a stale append-only record. This
    // deterministically exercises PID reuse without waiting for a kernel wrap.
    record_mock_broker(&gate, owner.id(), unrelated.pid)?;
    owner.shutdown(Duration::ZERO)?;
    unrelated.assert_running();
    drop(owner);
    unrelated.assert_running();
    Ok(())
}
