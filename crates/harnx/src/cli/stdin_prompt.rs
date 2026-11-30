//! Reading a prompt piped to harnx on stdin.

use anyhow::{Context, Result};
use is_terminal::IsTerminal;
use std::io::{stdin, Read};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::Duration;

/// How long a stdin read may go without any input before harnx says on
/// stderr what it is waiting for.
const WAIT_NOTICE_DELAY: Duration = Duration::from_secs(5);

const WAIT_NOTICE: &str = "harnx: reading the prompt from stdin until it is closed. \
     Pass the prompt as arguments, or run with `< /dev/null` to send none.";

/// Reads stdin to EOF unless it is a terminal, which yields an empty prompt.
pub(super) fn read_non_terminal_stdin() -> Result<String> {
    let stdin = stdin();
    if stdin.is_terminal() {
        return Ok(String::new());
    }
    read_piped_prompt(stdin.lock(), WAIT_NOTICE_DELAY, || {
        eprintln!("{WAIT_NOTICE}")
    })
}

/// Reads `reader` to EOF. If no input has arrived after `notice_delay`,
/// calls `on_wait` once so a silent wait doesn't look like a hang.
pub(super) fn read_piped_prompt(
    mut reader: impl Read,
    notice_delay: Duration,
    on_wait: impl FnOnce() + Send + 'static,
) -> Result<String> {
    let (first_read_done, first_read) = mpsc::channel::<()>();
    let notifier = thread::spawn(move || {
        if let Err(RecvTimeoutError::Timeout) = first_read.recv_timeout(notice_delay) {
            on_wait();
        }
    });
    let mut buf = vec![0; 8192];
    let first = loop {
        match reader.read(&mut buf) {
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            result => break result,
        }
    };
    drop(first_read_done);
    let _ = notifier.join();
    buf.truncate(first.context("Invalid stdin pipe")?);
    reader.read_to_end(&mut buf).context("Invalid stdin pipe")?;
    String::from_utf8(buf).context("Invalid stdin pipe")
}
