//! Size and scrolling of the `url` dialog, and when its URL is a link. Links are
//! read from the drawn cells: `hyperlink` marks them with an underline color.

use super::{modal, snapshot, tui_with_pending};
use crate::compaction_history::ArchiveView;
use crate::types::{InteractionFocus, TranscriptItem, Tui};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use pretty_assertions::assert_eq;
use ratatui::backend::TestBackend;
use ratatui::style::Color;
use ratatui::Terminal;
use std::collections::BTreeSet;

const PAGE_DOWN: Input = Input::Key(KeyCode::PageDown);
const PAGE_UP: Input = Input::Key(KeyCode::PageUp);

#[derive(Clone, Copy, Debug)]
enum Input {
    Key(KeyCode),
    /// A wheel event over this screen row.
    Wheel(MouseEventKind, u16),
}

/// What one frame shows.
#[derive(Debug, PartialEq)]
struct Shown {
    /// Screen rows without borders and padding.
    rows: Vec<String>,
    linked: String,
}

impl Shown {
    fn contains(&self, text: &str) -> bool {
        self.rows.iter().any(|row| row.contains(text))
    }

    /// The rows without the footer's countdown.
    fn scrolled_rows(&self) -> impl Iterator<Item = &String> {
        self.rows.iter().filter(|row| !row.contains("ENTER"))
    }

    fn row_of(&self, text: &str) -> usize {
        self.rows.iter().position(|row| row.contains(text)).unwrap()
    }
}

struct Screen {
    tui: Tui,
    terminal: Terminal<TestBackend>,
}

impl Screen {
    async fn new(kind: &str, message: &str, url: &str, (width, height): (u16, u16)) -> Self {
        let tui = tui_with_pending().await;
        let terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let mut screen = Self { tui, terminal };
        screen.set_dialog(kind, message, url, 0);
        screen
    }

    /// Replace the dialog's content; `queued` more requests wait behind it.
    fn set_dialog(&mut self, kind: &str, message: &str, url: &str, queued: usize) {
        let pending = &mut modal(&mut self.tui).pending;
        pending.kind = kind.into();
        pending.message = message.into();
        pending.payload = serde_json::json!({ "url": url });
        pending.pending_count = queued;
    }

    /// Open a read view and give the dialog the focus.
    fn open_read_view(&mut self) {
        let rows = (0..40)
            .map(|n| TranscriptItem::UserText {
                text: format!("archived {n}"),
                seq: None,
                timestamp: None,
            })
            .collect();
        self.tui.app.archive_browser = Some(ArchiveView::browser_for_tests(rows));
        self.tui.app.interaction_focus = InteractionFocus::Tray;
    }

    fn draw(&mut self) -> Shown {
        self.terminal.draw(|frame| self.tui.draw(frame)).unwrap();
        let buffer = self.terminal.backend().buffer();
        let text = |cells: &[ratatui::buffer::Cell]| -> String {
            cells.iter().map(|cell| cell.symbol()).collect()
        };
        let width = usize::from(buffer.area.width);
        let links: Vec<_> = buffer
            .content
            .iter()
            .filter(|cell| cell.underline_color != Color::Reset)
            .cloned()
            .collect();
        Shown {
            rows: buffer
                .content
                .chunks(width)
                .map(|row| text(row).trim_matches(['│', ' ']).to_string())
                .collect(),
            linked: text(&links),
        }
    }

    async fn input(&mut self, input: Input) -> Shown {
        match input {
            Input::Key(code) => {
                let key = KeyEvent::new(code, KeyModifiers::NONE);
                self.tui.handle_key(key).await.unwrap();
            }
            Input::Wheel(kind, row) => self.tui.handle_mouse(MouseEvent {
                kind,
                column: 5,
                row,
                modifiers: KeyModifiers::NONE,
            }),
        }
        self.draw()
    }

    /// This frame and those after each `input`, up to one that scrolls nothing.
    async fn repeat(&mut self, input: Input) -> Vec<Shown> {
        let mut frames = vec![self.draw()];
        loop {
            let frame = self.input(input).await;
            if frame
                .scrolled_rows()
                .eq(frames.last().unwrap().scrolled_rows())
            {
                return frames;
            }
            frames.push(frame);
        }
    }
}

/// `count` words that each fill a row `width` columns wide.
fn message_rows(count: usize, width: usize) -> Vec<String> {
    (0..count)
        .map(|n| format!("m{n:0>w$}", w = width - 1))
        .collect()
}

/// A URL that fills `count` distinct rows, each `width` columns wide.
fn url_rows(count: usize, width: usize) -> Vec<String> {
    let mut url = "https://example.com/".to_string();
    for n in 0.. {
        if url.len() >= count * width {
            break;
        }
        url.push_str(&format!("{n:03}/"));
    }
    url.truncate(count * width);
    url.as_bytes()
        .chunks(width)
        .map(|row| String::from_utf8(row.to_vec()).unwrap())
        .collect()
}

#[tokio::test]
async fn dialog_over_a_read_view_shows_the_whole_url() {
    // In a dialog half the screen high, `@evil.com` is on the first row below
    // the body, and 10-row steps from either end skip that row.
    let decoy = "https://accounts.google.com:443%2F";
    let url = format!("{decoy:x<546}@evil.com/{}", "x".repeat(770));
    let mut screen = Screen::new("url", "Connect", &url, (80, 24)).await;
    screen.open_read_view();

    let mut frames = screen.repeat(PAGE_DOWN).await;
    frames.extend(screen.repeat(PAGE_UP).await);
    assert!(frames.iter().any(|frame| frame.contains("@evil.com")));
    for frame in frames {
        assert_eq!(frame.linked, url);
        assert!(frame.contains("archived"), "{frame:?}");
    }
}

/// Scroll through dialogs of `size` whose URL starts at different rows, with and
/// without rows below it, and check what each frame shows. Returns whether the
/// URL became a link in each.
async fn scroll_dialogs(size: (u16, u16), url_height: usize, down: Input, up: Input) -> Vec<bool> {
    let width = usize::from(size.0) - 2;
    let url = url_rows(url_height, width);
    let mut linked = Vec::new();
    let mut screen = Screen::new("url", "", "", size).await;
    for (message_height, queued) in (1..=12).flat_map(|rows| [(rows, 0), (rows, 1)]) {
        let message = message_rows(message_height, width);
        screen.set_dialog("url", &message.join(" "), &url.concat(), queued);
        let content: BTreeSet<_> = message.iter().chain(&url).cloned().collect();
        let passes = [screen.repeat(down).await, screen.repeat(up).await];
        for frames in &passes {
            let seen: BTreeSet<_> = frames
                .iter()
                .flat_map(|frame| &frame.rows)
                .cloned()
                .collect();
            let missed: Vec<_> = content.difference(&seen).collect();
            assert!(
                missed.is_empty(),
                "{size:?}, {message_height}, {queued}: {missed:?}"
            );
            for frame in frames {
                let whole = url.iter().all(|row| frame.rows.contains(row));
                let expected = if whole { url.concat() } else { String::new() };
                assert_eq!(frame.linked, expected, "{size:?}, {frame:?}");
            }
        }
        let [down, up] = passes.map(|frames| frames.iter().any(|f| !f.linked.is_empty()));
        assert_eq!(down, up, "{size:?}, {message_height}, {queued}");
        linked.push(down);
    }
    linked
}

#[tokio::test]
async fn short_dialog_reaches_every_row_and_links_the_url_once_all_of_it_shows() {
    for height in 6..=12 {
        for width in [40, 80] {
            let linked = scroll_dialogs((width, height), 1, PAGE_DOWN, PAGE_UP).await;
            assert_eq!(linked, [true; 24], "{width}x{height}");
        }
    }
    for height in [10, 13] {
        // Up to the whole body: 2 borders and 2 footer rows.
        for url_height in 2..=usize::from(height) - 4 {
            let linked = scroll_dialogs((40, height), url_height, PAGE_DOWN, PAGE_UP).await;
            assert_eq!(linked, [true; 24], "{height}, {url_height}");
        }
    }
}

#[tokio::test]
async fn url_taller_than_the_dialog_is_never_a_link() {
    for height in 6..=12 {
        let url_height = usize::from(height) - 3;
        let linked = scroll_dialogs((40, height), url_height, PAGE_DOWN, PAGE_UP).await;
        assert_eq!(linked, [false; 24], "{height}");
    }
}

#[tokio::test]
async fn mouse_wheel_scrolls_the_dialog() {
    let down = Input::Wheel(MouseEventKind::ScrollDown, 2);
    let up = Input::Wheel(MouseEventKind::ScrollUp, 2);
    for height in 6..=12 {
        let body_height = usize::from(height) - 4;
        for url_height in body_height - 1..=body_height {
            let linked = scroll_dialogs((40, height), url_height, down, up).await;
            assert_eq!(linked, [true; 24], "{height}, {url_height}");
        }
    }
}

#[tokio::test]
async fn dialog_grows_to_the_whole_screen_before_it_scrolls() {
    for read_view in [false, true] {
        for height in [12, 24] {
            // 2 borders, 1 footer row and the blank row above the URL.
            let url = url_rows(3, 78);
            let message = message_rows(usize::from(height) - 7, 78);
            let mut screen =
                Screen::new("url", &message.join(" "), &url.concat(), (80, height)).await;
            if read_view {
                screen.open_read_view();
            }
            let shown = screen.draw();
            assert_eq!(shown.linked, url.concat());
            assert!(shown.rows[0].contains("Interaction"), "{shown:?}");
            assert!(!shown.contains("more"), "{shown:?}");
        }
    }
}

#[tokio::test]
async fn dialog_shows_that_there_is_more_to_scroll() {
    let message = message_rows(30, 78).join(" ");
    let mut screen = Screen::new("url", &message, "https://example.com/", (80, 12)).await;
    let first = screen.draw();
    assert_eq!(
        (first.contains("↑ more"), first.contains("↓ more")),
        (false, true)
    );
    let second = screen.input(PAGE_DOWN).await;
    assert_eq!(
        (second.contains("↑ more"), second.contains("↓ more")),
        (true, true)
    );
    let last = screen.repeat(PAGE_DOWN).await.pop().unwrap();
    assert_eq!(
        (last.contains("↑ more"), last.contains("↓ more")),
        (true, false)
    );
}

#[tokio::test]
async fn other_dialogs_keep_half_the_screen_and_scroll_only_under_the_mouse() {
    let message = message_rows(20, 78);
    let mut screen = Screen::new("confirm", &message.join(" "), "", (80, 24)).await;
    screen.open_read_view();
    let first = screen.draw();
    assert_eq!(first.row_of("Middleware confirmation"), 12);

    // Over the read view, the wheel scrolls that instead.
    let above = screen
        .input(Input::Wheel(MouseEventKind::ScrollDown, 5))
        .await;
    assert_ne!(above.rows[..12], first.rows[..12]);
    assert_eq!(above.rows[12..20], first.rows[12..20]);

    let over = screen
        .input(Input::Wheel(MouseEventKind::ScrollDown, 15))
        .await;
    assert_eq!(over.rows[..12], above.rows[..12]);
    assert_eq!(over.rows[13], message[3]);

    // While the read view covers the dialog, the whole screen is the view's.
    screen.tui.app.interaction_focus = InteractionFocus::Reading;
    let reading = screen.draw();
    let scrolled = screen
        .input(Input::Wheel(MouseEventKind::ScrollDown, 15))
        .await;
    assert_ne!(scrolled, reading);

    screen.tui.app.interaction_focus = InteractionFocus::Tray;
    let frames = screen.repeat(PAGE_DOWN).await;
    for row in &message[3..] {
        assert!(frames.iter().any(|frame| frame.contains(row)), "{row}");
    }
}

/// Browsing without a focused row doesn't count as a read view, so the dialog is
/// drawn over the whole screen. Every place that leaves browsing clears both, so
/// this forces the state, like the stale browsing tests in `review_cycle`.
#[tokio::test]
async fn dialog_over_a_stale_browsing_view_scrolls_instead_of_the_view() {
    let long = message_rows(20, 78);
    let mut screen = Screen::new("confirm", "", "", (80, 14)).await;
    for n in 0..40 {
        screen.tui.app.transcript.push(TranscriptItem::UserText {
            text: format!("transcript {n}"),
            seq: None,
            timestamp: None,
        });
    }
    screen.tui.app.transcript_browsing = true;
    screen.tui.app.transcript_focus = None;
    let dialog = screen.tui.app.modal.take();
    let view = screen.draw();
    screen.tui.app.modal = dialog;

    screen.set_dialog("confirm", &long.join(" "), "", 0);
    let first = screen.draw();
    assert_eq!(first.row_of("Middleware confirmation"), 0);
    assert_eq!(first.rows[1], long[0]);
    let height = long.iter().filter(|row| first.contains(row)).count();
    for (input, top) in [
        (PAGE_DOWN, height),
        (PAGE_UP, 0),
        (Input::Wheel(MouseEventKind::ScrollDown, 0), 3),
        (Input::Wheel(MouseEventKind::ScrollUp, 13), 0),
    ] {
        assert_eq!(screen.input(input).await.rows[1], long[top], "{input:?}");
        assert_eq!(screen.draw().rows[1], long[top], "{input:?}, drawn again");
    }

    // A dialog that needs only the lower rows covers the upper ones too.
    screen.set_dialog("confirm", "Short", "", 0);
    for row in 0..14 {
        for kind in [MouseEventKind::ScrollDown, MouseEventKind::ScrollUp] {
            screen.input(Input::Wheel(kind, row)).await;
            let dialog = screen.tui.app.modal.take();
            assert_eq!(screen.draw(), view, "{kind:?} over row {row}");
            screen.tui.app.modal = dialog;
        }
    }
    screen.tui.app.modal = None;
    let scrolled =
        [MouseEventKind::ScrollDown, MouseEventKind::ScrollUp].map(|kind| Input::Wheel(kind, 0));
    let mut moved = false;
    for input in scrolled {
        moved |= screen.input(input).await != view;
    }
    assert!(moved, "the view can scroll");
}

#[tokio::test]
async fn dialog_draws_at_any_size() {
    let url = url_rows(4, 30).concat();
    for read_view in [false, true] {
        let mut screen = Screen::new("url", "Connect Jira", &url, (1, 1)).await;
        if read_view {
            screen.open_read_view();
        }
        for (width, height) in (1..=12).flat_map(|w| (1..=12).map(move |h| (w * 3 - 2, h))) {
            screen.terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            let linked = screen.draw().linked;
            assert!(linked.is_empty() || linked == url, "{width}x{height}");
        }
    }
}

#[tokio::test]
async fn completion_popup_does_not_cover_the_dialog() {
    let url = url_rows(17, 78).concat();
    let mut screen = Screen::new("url", "Connect Jira", &url, (80, 24)).await;
    let pending = modal(&mut screen.tui).pending.clone();
    screen.tui.app.modal = None;
    screen.tui.interactions.pending = None;
    screen.tui.app.completions = vec![(".command-to-complete".into(), None); 8];
    assert!(screen.draw().contains("Completions"));

    snapshot(&mut screen.tui, Some(pending));
    let shown = screen.draw();
    assert!(!shown.contains("Completions"), "{shown:?}");
    assert_eq!(shown.linked, url);
}
