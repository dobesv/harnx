//! Live observation is nonblocking; terminal collection waits for reader EOF.

use anyhow::{bail, Context, Result};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(super) struct OutputPump {
    receiver: Receiver<io::Result<String>>,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl OutputPump {
    // qual:allow(complexity, unsafe) reason: "fcntl makes anonymous child pipes nonblocking so reader cancellation cannot hang on an inherited writer"
    pub(super) fn start<R: Read + AsRawFd + Send + 'static>(pipe: R) -> Result<Self> {
        // A descendant may retain a write end after the CLI exits. Nonblocking
        // reads let Drop stop the reader even without EOF or a complete line.
        let fd = pipe.as_raw_fd();
        // SAFETY: the owned pipe keeps fd valid through both fcntl calls.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags == -1 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } == -1
        {
            return Err(io::Error::last_os_error()).context("make output pipe nonblocking");
        }
        let (sender, receiver) = std::sync::mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let reader_stop = stop.clone();
        let handle = std::thread::spawn(move || {
            if let Err(error) = read_output(pipe, &sender, &reader_stop) {
                let _ = sender.send(Err(error));
            }
        });
        Ok(Self {
            receiver,
            stop,
            handle: Some(handle),
        })
    }

    pub(super) fn wait_for_line(&self, needle: &str, budget: Duration) -> Result<String> {
        let deadline = Instant::now() + budget;
        loop {
            match self
                .receiver
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            {
                Ok(line) => {
                    let line = line?;
                    if line.contains(needle) {
                        return Ok(line);
                    }
                    anyhow::ensure!(
                        Instant::now() < deadline || self.reader_finished(),
                        "no output line matching {needle:?} within {budget:?}"
                    );
                }
                Err(RecvTimeoutError::Timeout) => {
                    bail!("no output line matching {needle:?} within {budget:?}")
                }
                Err(RecvTimeoutError::Disconnected) => {
                    bail!("output closed before a line matching {needle:?} appeared")
                }
            }
        }
    }

    pub(super) fn drain(&self) -> Result<Vec<String>> {
        self.receiver
            .try_iter()
            .collect::<io::Result<Vec<_>>>()
            .context("read live child output")
    }

    pub(super) fn finish(&mut self) -> Result<Vec<String>> {
        self.finish_with_budget(Duration::from_secs(60))
    }

    pub(super) fn finish_with_budget(&mut self, budget: Duration) -> Result<Vec<String>> {
        let result = self.collect_until_eof(budget);
        // A borrowed collector must also stop and join on errors: the caller
        // retains this pump and its ChildOwner for post-exit assertions.
        self.stop.store(true, Ordering::Relaxed);
        let joined = self.handle.take().map(|handle| handle.join());
        let lines = result?;
        anyhow::ensure!(
            joined.is_none_or(|result| result.is_ok()),
            "output reader panicked"
        );
        Ok(lines)
    }

    fn collect_until_eof(&self, budget: Duration) -> Result<Vec<String>> {
        let deadline = Instant::now() + budget;
        let mut lines = Vec::new();
        loop {
            match self
                .receiver
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            {
                Ok(line) => {
                    lines.push(line.context("read terminal child output")?);
                    // Ready output/EOF wins over an elapsed wait budget. A
                    // finished reader has only a finite backlog; a live writer
                    // must not extend the deadline by continuously producing.
                    anyhow::ensure!(
                        Instant::now() < deadline || self.reader_finished(),
                        "output reader did not reach EOF within {budget:?}; collected: {lines:?}"
                    );
                }
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {
                    bail!("output reader did not reach EOF within {budget:?}; collected: {lines:?}")
                }
            }
        }
        Ok(lines)
    }

    fn reader_finished(&self) -> bool {
        self.handle
            .as_ref()
            .is_some_and(|handle| handle.is_finished())
    }
}

impl Drop for OutputPump {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn read_output<R: Read + AsRawFd>(
    mut pipe: R,
    sender: &Sender<io::Result<String>>,
    stop: &AtomicBool,
) -> io::Result<()> {
    let mut pending = Vec::new();
    let mut buffer = [0; 4096];
    while !stop.load(Ordering::Relaxed) {
        match pipe.read(&mut buffer) {
            Ok(0) => {
                if !pending.is_empty() {
                    send_line(sender, pending)?;
                }
                return Ok(());
            }
            Ok(count) => {
                pending.extend_from_slice(&buffer[..count]);
                while let Some(end) = pending.iter().position(|byte| *byte == b'\n') {
                    send_line(sender, pending.drain(..=end).collect())?;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                wait_readable(pipe.as_raw_fd())?;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

// qual:allow(complexity, unsafe) reason: "poll bounds the idle wait while allowing Drop to cancel a reader whose pipe never reaches EOF"
fn wait_readable(fd: std::os::fd::RawFd) -> io::Result<()> {
    let mut fd = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one valid pollfd, with the pipe owned by the calling reader.
    if unsafe { libc::poll(&mut fd, 1, 25) } < 0 {
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
    Ok(())
}

fn send_line(sender: &Sender<io::Result<String>>, mut bytes: Vec<u8>) -> io::Result<()> {
    if bytes.last() == Some(&b'\n') {
        bytes.pop();
        if bytes.last() == Some(&b'\r') {
            bytes.pop();
        }
    }
    let line = String::from_utf8(bytes)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    sender
        .send(Ok(line))
        .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "output receiver dropped"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn zero_budget_collects_completed_reader_backlog_and_eof() -> Result<()> {
        let (reader, mut writer) = io::pipe()?;
        writer.write_all(b"first\nsecond\n")?;
        drop(writer);
        let mut pump = OutputPump::start(reader)?;
        let deadline = Instant::now() + Duration::from_secs(60);
        while !pump.reader_finished() {
            anyhow::ensure!(Instant::now() < deadline, "reader did not finish");
            std::thread::yield_now();
        }
        assert_eq!(
            pump.finish_with_budget(Duration::ZERO)?,
            ["first", "second"]
        );
        Ok(())
    }

    #[test]
    fn continuously_produced_lines_cannot_extend_collection_budget() -> Result<()> {
        let (reader, mut writer) = io::pipe()?;
        let writer = std::thread::spawn(
            move || {
                while writer.write_all(b"still writing\n").is_ok() {}
            },
        );
        let mut pump = OutputPump::start(reader)?;
        let result = pump.finish_with_budget(Duration::from_millis(100));
        // Cancellation closes the read end and releases a blocked writer too.
        writer.join().expect("writer should not panic");
        assert!(result.is_err(), "continuous output must time out");
        Ok(())
    }
}
