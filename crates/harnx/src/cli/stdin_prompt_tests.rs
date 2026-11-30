//! Where the prompt text comes from: arguments first, piped stdin otherwise.
use super::stdin_prompt::read_piped_prompt;
use super::*;
use std::io::{Cursor, Read};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

fn unread_stdin() -> Result<String> {
    panic!("stdin must not be read when the prompt is given as arguments")
}

#[test]
fn prompt_arguments_leave_stdin_unread() {
    for argv in [
        vec!["harnx", "prompt", "hello", "there"],
        vec!["harnx", "-a", "smoke", "prompt", "hello", "there"],
        vec!["harnx", "--", "hello", "there"],
    ] {
        let cli = Cli::try_parse_from(&argv).unwrap();
        assert_eq!(
            cli.text_or_else(unread_stdin).unwrap().as_deref(),
            Some("hello there"),
            "{argv:?}"
        );
    }
}

#[test]
fn without_prompt_arguments_stdin_supplies_the_trimmed_prompt() {
    for argv in [vec!["harnx", "prompt"], vec!["harnx"]] {
        let cli = Cli::try_parse_from(&argv).unwrap();
        let text = cli
            .text_or_else(|| Ok("\n  piped prompt \n".to_string()))
            .unwrap();
        assert_eq!(text.as_deref(), Some("piped prompt"), "{argv:?}");
    }
}

#[test]
fn blank_stdin_without_prompt_arguments_means_no_prompt() {
    let cli = Cli::try_parse_from(["harnx", "prompt"]).unwrap();
    assert_eq!(cli.text_or_else(|| Ok(" \n\t".to_string())).unwrap(), None);
}

#[test]
fn ready_stdin_is_read_without_a_wait_notice() {
    let noticed = Arc::new(AtomicBool::new(false));
    let flag = noticed.clone();
    let text = read_piped_prompt(
        Cursor::new(b"ready prompt".to_vec()),
        Duration::from_secs(3600),
        move || flag.store(true, Ordering::SeqCst),
    )
    .unwrap();
    assert_eq!(text, "ready prompt");
    assert!(!noticed.load(Ordering::SeqCst));
}

/// Blocks its first read until the wait notice fires, like a pipe whose
/// writer has not sent anything yet.
struct SilentUntilNoticed {
    notice: mpsc::Receiver<()>,
    rest: Cursor<Vec<u8>>,
}

impl Read for SilentUntilNoticed {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let _ = self.notice.recv();
        self.rest.read(buf)
    }
}

#[test]
fn silent_stdin_gets_a_wait_notice_then_still_reads_the_prompt() {
    let (noticed, notice) = mpsc::channel();
    let reader = SilentUntilNoticed {
        notice,
        rest: Cursor::new(b"late prompt".to_vec()),
    };
    let text = read_piped_prompt(reader, Duration::from_millis(10), move || {
        noticed.send(()).unwrap()
    })
    .unwrap();
    assert_eq!(text, "late prompt");
}

#[test]
fn invalid_utf8_stdin_is_an_error() {
    let err = read_piped_prompt(
        Cursor::new(vec![0xff, 0xfe]),
        Duration::from_secs(3600),
        || {},
    )
    .unwrap_err();
    assert!(format!("{err:#}").contains("Invalid stdin pipe"), "{err:#}");
}
