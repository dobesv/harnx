//! In-place rewriting of repeated stderr progress lines for the
//! non-interactive CLI.
//!
//! Long-running sub-agents and tool calls report progress every few seconds
//! (`[sub-agent] running ... elapsed=20s`, `⋯ tool still running (20s)`).
//! On an interactive stderr, an update for the same sub-agent or tool call
//! overwrites the previous one when nothing else was printed in between, so
//! a long wait shows one changing line instead of dozens. Pipes, log files
//! and `TERM=dumb` keep one line per update.
//!
//! A rewrite moves the cursor up over the previous progress line and clears
//! everything below it, so nothing else may have reached stderr since that
//! line. Output the sink sees ends the chain. Code that writes to stderr
//! without the sink, such as the broker notice thread
//! (`broker_notice_stderr`), wraps the write in
//! [`crate::stderr_guard::write_external_stderr`]: it counts the write, and
//! the sink starts a new line when the count moved since its last progress
//! line. The sink holds the same lock from deciding on a rewrite until the
//! line is recorded, so a notice can't land in between. It takes the lock
//! only when a rewrite is possible at all.

use std::io::IsTerminal;
use std::sync::MutexGuard;

use crate::stderr_guard::{external_stderr, ExternalStderr};

use unicode_width::UnicodeWidthStr;

/// What a progress line reports on. Only an update with the same key may
/// overwrite the previous progress line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ProgressKey {
    /// A sub-agent invocation, keyed by invocation ID.
    SubAgent(String),
    /// A tool call's "still running" timer, keyed by tool call ID.
    ToolTimer(String),
}

/// The last progress line printed to stderr, if a later update may overwrite it.
struct LastProgressLine {
    key: ProgressKey,
    /// Terminal rows the line took, counting wrapping and embedded newlines.
    rows: usize,
    /// Terminal width when the line was printed. After a resize the line may
    /// have been reflowed (or not), so its row count is unknown.
    columns: usize,
    /// [`ExternalStderr`] write count when the line was printed.
    external_writes: u64,
}

/// A progress line about to be printed, from [`ProgressLines::begin`].
pub(crate) struct ProgressWrite {
    /// Escape sequence to print before the line, which moves the cursor back
    /// over the previous progress line for the same key and clears it.
    /// `None` means the line starts below everything already printed.
    pub(super) prefix: Option<String>,
    /// Set when this line may be recorded for a later rewrite: rewriting is
    /// enabled and the terminal width is known.
    measured: Option<Measured>,
}

struct Measured {
    /// Terminal width sampled before printing.
    columns: usize,
    /// [`ExternalStderr`] write count sampled before printing.
    external_writes: u64,
    /// Keeps counted outside writes out until [`ProgressLines::finish`].
    _external: MutexGuard<'static, u64>,
}

pub(crate) struct ProgressLines {
    /// Whether stderr is an interactive terminal that understands cursor movement.
    pub(super) enabled: bool,
    /// Current width of the terminal on stderr, or `None` when it can't be read.
    pub(super) columns: fn() -> Option<usize>,
    /// Writes to stderr made without the sink.
    external: &'static ExternalStderr,
    last: Option<LastProgressLine>,
}

impl ProgressLines {
    /// Rewriting is enabled when stderr is a terminal other than `TERM=dumb`.
    pub(super) fn detect() -> Self {
        let term = std::env::var("TERM").ok();
        Self {
            enabled: detect_enabled(std::io::stderr().is_terminal(), term.as_deref()),
            columns: stderr_columns,
            external: external_stderr(),
            last: None,
        }
    }

    /// Fixed terminal settings for tests, which can't rely on what the test
    /// runner connected stderr to.
    #[cfg(test)]
    pub(super) fn fixed(enabled: bool, columns: fn() -> Option<usize>) -> Self {
        Self {
            enabled,
            columns,
            // Each test gets its own count, so parallel tests don't interfere.
            external: Box::leak(Box::new(ExternalStderr::new())),
            last: None,
        }
    }

    /// Like [`Self::fixed`], counting outside writes in `external`.
    #[cfg(test)]
    pub(crate) fn fixed_with_external(
        enabled: bool,
        columns: fn() -> Option<usize>,
        external: &'static ExternalStderr,
    ) -> Self {
        Self {
            external,
            ..Self::fixed(enabled, columns)
        }
    }

    /// Forget the last progress line because other output followed it.
    pub(super) fn break_chain(&mut self) {
        self.last = None;
    }

    /// Start printing a progress line for `key`: work out whether it may
    /// overwrite the previous one. Print the returned prefix and the line,
    /// then pass it to [`Self::finish`].
    ///
    /// When rewriting is possible, this samples the terminal width and holds
    /// the [`ExternalStderr`] lock until `finish`, so no counted outside
    /// write lands between the check and the printed line.
    pub(super) fn begin(&self, key: &ProgressKey) -> ProgressWrite {
        let measured = if self.enabled {
            self.current_columns().map(|columns| {
                let external = self.external.guard();
                Measured {
                    columns,
                    external_writes: *external,
                    _external: external,
                }
            })
        } else {
            None
        };
        ProgressWrite {
            prefix: measured
                .as_ref()
                .and_then(|measured| self.rewrite_prefix(key, measured)),
            measured,
        }
    }

    /// Escape sequence that moves the cursor back to the start of the
    /// previous progress line for `key` and clears it and everything below.
    /// `None` means the update must start a new line: the last line was for
    /// something else or must stay visible, something wrote to stderr since,
    /// or the terminal width changed since that line was printed, so the
    /// rows to move up can't be counted.
    fn rewrite_prefix(&self, key: &ProgressKey, measured: &Measured) -> Option<String> {
        let last = self.last.as_ref().filter(|last| {
            last.key == *key
                && last.columns == measured.columns
                && last.external_writes == measured.external_writes
        })?;
        let rows = last.rows;
        // Literal escapes, like the ANSI styling this sink already writes,
        // so they go out in the same write as the replacement line.
        Some(format!("\x1b[{rows}A\r\x1b[J"))
    }

    /// Record the progress line `write` just printed for `key`. A `keep`
    /// line (a failure or a pending question) is never overwritten, so the
    /// next update starts a new line below it. Neither is a line printed
    /// while the terminal was resized (it's unclear which width it wrapped
    /// at) or one with control characters other than newlines, since its row
    /// count is unknown either way.
    pub(super) fn finish(
        &mut self,
        write: ProgressWrite,
        key: ProgressKey,
        plain: &str,
        keep: bool,
    ) {
        let measured = write
            .measured
            .filter(|measured| !keep && self.current_columns() == Some(measured.columns));
        self.last = measured.and_then(|measured| {
            Some(LastProgressLine {
                key,
                rows: rows(plain, measured.columns)?,
                columns: measured.columns,
                external_writes: measured.external_writes,
            })
        });
    }

    /// The prefix the next line for `key` would get.
    #[cfg(test)]
    pub(crate) fn next_prefix(&self, key: &ProgressKey) -> Option<String> {
        self.begin(key).prefix
    }

    /// Print-free [`Self::begin`] and [`Self::finish`] for a line.
    #[cfg(test)]
    pub(crate) fn record(&mut self, key: ProgressKey, plain: &str, keep: bool) {
        let write = self.begin(&key);
        self.finish(write, key, plain, keep);
    }

    fn current_columns(&self) -> Option<usize> {
        (self.columns)().filter(|columns| *columns > 0)
    }
}

/// Terminal rows `plain` (the line without styling escapes) takes on a
/// terminal `columns` wide. Each newline-separated part wraps on its own and
/// takes at least one row. `None` when the line holds other control
/// characters, such as a carriage return, tab or escape, whose effect on the
/// cursor can't be counted from the text.
fn rows(plain: &str, columns: usize) -> Option<usize> {
    if plain.chars().any(|c| c.is_control() && c != '\n') {
        return None;
    }
    Some(
        plain
            .split('\n')
            .map(|part| part.width().div_ceil(columns).max(1))
            .sum(),
    )
}

/// Whether to rewrite progress lines, given whether stderr is a terminal and
/// the value of `TERM`. `TERM=dumb` marks a terminal without cursor movement.
fn detect_enabled(stderr_is_terminal: bool, term: Option<&str>) -> bool {
    stderr_is_terminal && term != Some("dumb")
}

/// Width of the terminal stderr is connected to. Asks stderr itself rather
/// than `/dev/tty` or stdout (as `crossterm::terminal::size` does), since
/// those can be a different terminal or a pipe.
#[cfg(unix)]
fn stderr_columns() -> Option<usize> {
    fd_columns(std::io::stderr())
}

/// Without a way to read stderr's width, never rewrite.
#[cfg(not(unix))]
fn stderr_columns() -> Option<usize> {
    None
}

/// Terminal width of `fd`, or `None` when it isn't a terminal.
#[cfg(unix)]
fn fd_columns(fd: impl std::os::fd::AsFd) -> Option<usize> {
    let size = rustix::termios::tcgetwinsize(fd).ok()?;
    (size.ws_col > 0).then_some(usize::from(size.ws_col))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enabled(columns: fn() -> Option<usize>) -> ProgressLines {
        ProgressLines::fixed(true, columns)
    }

    fn tool(id: &str) -> ProgressKey {
        ProgressKey::ToolTimer(id.to_string())
    }

    #[test]
    fn same_key_rewrites_one_row() {
        let mut lines = enabled(|| Some(80));
        assert_eq!(lines.next_prefix(&tool("a")), None);
        lines.record(tool("a"), "⋯ bash_exec still running (10s)", false);
        assert_eq!(
            lines.next_prefix(&tool("a")).as_deref(),
            Some("\x1b[1A\r\x1b[J")
        );
    }

    #[test]
    fn wrapped_line_moves_up_every_row() {
        let mut lines = enabled(|| Some(10));
        lines.record(tool("a"), &"x".repeat(25), false);
        assert_eq!(
            lines.next_prefix(&tool("a")).as_deref(),
            Some("\x1b[3A\r\x1b[J")
        );
        // A line exactly as wide as the terminal takes one row.
        lines.record(tool("a"), &"x".repeat(10), false);
        assert_eq!(
            lines.next_prefix(&tool("a")).as_deref(),
            Some("\x1b[1A\r\x1b[J")
        );
    }

    #[test]
    fn different_key_break_or_keep_starts_new_line() {
        let mut lines = enabled(|| Some(80));
        lines.record(tool("a"), "a", false);
        assert_eq!(lines.next_prefix(&tool("b")), None);
        assert_eq!(lines.next_prefix(&ProgressKey::SubAgent("a".into())), None);

        lines.break_chain();
        assert_eq!(lines.next_prefix(&tool("a")), None);

        lines.record(tool("a"), "a", true);
        assert_eq!(lines.next_prefix(&tool("a")), None);
    }

    #[test]
    fn detect_enabled_needs_a_terminal_that_is_not_dumb() {
        assert!(detect_enabled(true, Some("xterm-256color")));
        assert!(detect_enabled(true, None));
        assert!(!detect_enabled(true, Some("dumb")));
        assert!(!detect_enabled(false, Some("xterm-256color")));
        assert!(!detect_enabled(false, None));
    }

    #[test]
    fn zero_columns_never_rewrites() {
        let mut lines = enabled(|| Some(0));
        lines.record(tool("a"), "a", false);
        assert_eq!(lines.next_prefix(&tool("a")), None);
    }

    #[test]
    fn resized_terminal_starts_new_line() {
        let mut lines = enabled(|| Some(80));
        lines.record(tool("a"), "a", false);
        lines.columns = || Some(100);
        assert_eq!(lines.next_prefix(&tool("a")), None);
        // The next line is recorded at the new width and can be rewritten.
        lines.record(tool("a"), "a", false);
        assert_eq!(
            lines.next_prefix(&tool("a")).as_deref(),
            Some("\x1b[1A\r\x1b[J")
        );
    }

    #[test]
    fn rows_count_display_width_not_bytes() {
        let mut lines = enabled(|| Some(10));
        // An empty line still occupies one row.
        lines.record(tool("a"), "", false);
        assert_eq!(
            lines.next_prefix(&tool("a")).as_deref(),
            Some("\x1b[1A\r\x1b[J")
        );
        // Ten "⋯" are 30 bytes but 10 columns: one row.
        lines.record(tool("a"), &"⋯".repeat(10), false);
        assert_eq!(
            lines.next_prefix(&tool("a")).as_deref(),
            Some("\x1b[1A\r\x1b[J")
        );
        // Six double-width "界" are 6 chars but 12 columns: two rows.
        lines.record(tool("a"), &"界".repeat(6), false);
        assert_eq!(
            lines.next_prefix(&tool("a")).as_deref(),
            Some("\x1b[2A\r\x1b[J")
        );
    }

    #[cfg(unix)]
    #[test]
    fn fd_columns_reads_a_pty_and_rejects_a_pipe() {
        use rustix::pty::{grantpt, openpt, ptsname, unlockpt, OpenptFlags};
        use rustix::termios::{tcsetwinsize, Winsize};
        use std::os::unix::fs::OpenOptionsExt;

        let (reader, _writer) = std::io::pipe().unwrap();
        assert_eq!(fd_columns(&reader), None);

        let controller = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
        grantpt(&controller).unwrap();
        unlockpt(&controller).unwrap();
        let name = ptsname(&controller, Vec::new()).unwrap();
        // NOCTTY keeps the PTY from becoming the test process's controlling
        // terminal.
        let terminal = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOCTTY)
            .open(name.to_str().unwrap())
            .unwrap();
        tcsetwinsize(
            &terminal,
            Winsize {
                ws_row: 24,
                ws_col: 132,
                ws_xpixel: 0,
                ws_ypixel: 0,
            },
        )
        .unwrap();
        assert_eq!(fd_columns(&terminal), Some(132));
    }

    #[test]
    fn disabled_or_unknown_width_never_rewrites() {
        let mut lines = enabled(|| None);
        lines.record(tool("a"), "a", false);
        assert_eq!(lines.next_prefix(&tool("a")), None);

        let mut lines = ProgressLines::fixed(false, || Some(80));
        lines.record(tool("a"), "a", false);
        assert_eq!(lines.next_prefix(&tool("a")), None);
    }

    #[test]
    fn resize_while_printing_starts_new_line() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static COLUMNS: AtomicUsize = AtomicUsize::new(80);
        let mut lines = enabled(|| Some(COLUMNS.load(Ordering::SeqCst)));
        let write = lines.begin(&tool("a"));
        // The terminal is resized after the width was sampled but before
        // the line was recorded.
        COLUMNS.store(100, Ordering::SeqCst);
        lines.finish(write, tool("a"), "a", false);
        // Even back at the width sampled before printing, the line's row
        // count is unknown.
        COLUMNS.store(80, Ordering::SeqCst);
        assert_eq!(lines.next_prefix(&tool("a")), None);

        // A line printed at a stable width can be rewritten again.
        lines.record(tool("a"), "a", false);
        assert_eq!(
            lines.next_prefix(&tool("a")).as_deref(),
            Some("\x1b[1A\r\x1b[J")
        );
    }

    #[test]
    fn external_write_starts_new_line() {
        static EXTERNAL: ExternalStderr = ExternalStderr::new();
        let mut lines = ProgressLines::fixed_with_external(true, || Some(80), &EXTERNAL);
        lines.record(tool("a"), "a", false);
        assert_eq!(EXTERNAL.write(|| 7), 7);
        assert_eq!(lines.next_prefix(&tool("a")), None);

        lines.record(tool("a"), "a", false);
        assert_eq!(
            lines.next_prefix(&tool("a")).as_deref(),
            Some("\x1b[1A\r\x1b[J")
        );
    }

    #[test]
    fn begin_holds_the_external_lock_only_when_it_may_rewrite() {
        static EXTERNAL: ExternalStderr = ExternalStderr::new();
        let mut lines = ProgressLines::fixed_with_external(true, || Some(80), &EXTERNAL);
        let write = lines.begin(&tool("a"));
        assert!(EXTERNAL.is_held());
        lines.finish(write, tool("a"), "a", false);
        assert!(!EXTERNAL.is_held());

        for lines in [
            ProgressLines::fixed_with_external(false, || Some(80), &EXTERNAL),
            ProgressLines::fixed_with_external(true, || None, &EXTERNAL),
        ] {
            let write = lines.begin(&tool("a"));
            assert!(!EXTERNAL.is_held());
            drop(write);
        }
    }

    #[test]
    fn embedded_newlines_count_each_part() {
        let mut lines = enabled(|| Some(10));
        // One row, one row, then 25 columns wrapped to three rows.
        lines.record(tool("a"), &format!("a\nb\n{}", "x".repeat(25)), false);
        assert_eq!(
            lines.next_prefix(&tool("a")).as_deref(),
            Some("\x1b[5A\r\x1b[J")
        );
        // An empty part between newlines still takes a row.
        lines.record(tool("a"), "a\n\nb", false);
        assert_eq!(
            lines.next_prefix(&tool("a")).as_deref(),
            Some("\x1b[3A\r\x1b[J")
        );
    }

    #[test]
    fn other_control_characters_start_new_line() {
        for plain in ["a\rb", "a\tb", "a\x1b[2Kb", "a\u{85}b"] {
            let mut lines = enabled(|| Some(80));
            lines.record(tool("a"), plain, false);
            assert_eq!(lines.next_prefix(&tool("a")), None, "{plain:?}");
        }
    }
}
