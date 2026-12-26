//! Web links in the drawn screen: which cells link where, and how the `→` rows
//! that show a whole URL scroll, focus and wrap. `hyperlink::tests` checks the
//! bytes that reach the terminal.

use super::TuiTestHarness;
use crate::compaction_history::ArchiveView;
use crate::hyperlink::{cell_target, is_registered};
use crate::interaction_confirmation::{InteractionKey, InteractionModal, PendingConfirmation};
use crate::markdown_render::{extract_markdown_links, render_markdown};
use crate::surfaces::{SurfaceActionModal, SurfaceSnapshot};
use crate::types::{
    CidDocView, ExitPhase, ExitWorkerState, ModalState, MonitoredSessionKey, MonitoredSessionState,
    SubAgentStatus, SubAgentView, TranscriptItem,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEventKind};
use pretty_assertions::assert_eq;
use ratatui::buffer::{Buffer, Cell};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::widgets::Widget;
use ratatui_widget_scrolling::ScrollState;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

mod documents;

/// A URL whose rows all differ, so that a test can tell them apart.
fn numbered_url(host: &str, segments: usize) -> String {
    let path: Vec<_> = (0..segments).map(|n| format!("{n:03}")).collect();
    format!("https://{host}/{}", path.join("/"))
}

fn link(text: &str, url: &str) -> TranscriptItem {
    TranscriptItem::MarkdownLink {
        text: text.into(),
        url: url.into(),
    }
}

fn assistant(text: &str) -> TranscriptItem {
    TranscriptItem::AssistantText {
        text: text.into(),
        seq: None,
        timestamp: None,
        rendered_cache: None,
    }
}

/// The rows that a link takes up: all of its text, cut only where a row is full.
fn link_rows(text: &str, url: &str, width: usize) -> Vec<String> {
    let chars: Vec<_> = format!("  → {text} ({url})").chars().collect();
    chars.chunks(width).map(String::from_iter).collect()
}

fn rows(harness: &TuiTestHarness) -> Vec<String> {
    let screen = harness.screen_contents();
    screen.lines().map(|row| row.trim_end().into()).collect()
}

fn cells(harness: &TuiTestHarness) -> &[Cell] {
    &harness.terminal.backend().buffer().content
}

/// The drawn text that links to `url`.
fn linked_text(cells: &[Cell], url: &str) -> String {
    cells
        .iter()
        .filter(|cell| cell_target(cell).as_deref() == Some(url))
        .map(Cell::symbol)
        .collect()
}

fn assert_nothing_linked(harness: &TuiTestHarness) {
    let targets: Vec<_> = cells(harness).iter().filter_map(cell_target).collect();
    assert!(targets.is_empty(), "{targets:?}");
}

async fn press(harness: &mut TuiTestHarness, code: KeyCode, modifiers: KeyModifiers) {
    let key = KeyEvent::new(code, modifiers);
    harness.tui().handle_key(key).await.unwrap();
    harness.render();
}

async fn keys(harness: &mut TuiTestHarness, codes: &[KeyCode]) {
    for code in codes {
        press(harness, *code, KeyModifiers::NONE).await;
    }
}

fn resize(harness: &mut TuiTestHarness, width: u16, height: u16) {
    harness.terminal.backend_mut().resize(width, height);
    harness.render();
}

/// The views that list transcript items.
#[derive(Clone, Copy, Debug, PartialEq)]
enum View {
    Main,
    Browsing,
    Child,
    Archive,
}

const VIEWS: [View; 4] = [View::Main, View::Browsing, View::Child, View::Archive];
const FOCUS_VIEWS: [View; 3] = [View::Browsing, View::Child, View::Archive];

fn child_key() -> MonitoredSessionKey {
    MonitoredSessionKey {
        cluster: "test-cluster".into(),
        agent: "worker".into(),
        session_id: "child".into(),
    }
}

impl View {
    /// A screen of `size` that shows `items` in this view, with the last item
    /// focused if the view has a focus.
    async fn open(self, items: Vec<TranscriptItem>, size: (u16, u16)) -> TuiTestHarness {
        let mut harness = TuiTestHarness::with_size(size.0, size.1).await;
        let tui = harness.tui();
        tui.clear_transcript();
        let last = items.len() - 1;
        match self {
            View::Main => tui.app.transcript = items,
            View::Browsing => {
                tui.app.transcript = items;
                assert!(tui.enter_transcript_browsing());
            }
            View::Child => {
                let mut state = MonitoredSessionState::new(SubAgentStatus::Completed);
                state.transcript = items;
                state.transcript_focus = Some(last);
                state.scroll_to_focused_item = true;
                state.scroll.follow = false;
                tui.app.monitored_sessions.insert(child_key(), state);
                tui.app.subagent_view_stack.push(SubAgentView {
                    key: child_key(),
                    status: SubAgentStatus::Completed,
                    progress: None,
                });
            }
            View::Archive => {
                let mut browser = ArchiveView::browser_for_tests(items);
                browser.views[0].focus = Some(last);
                tui.app.archive_browser = Some(browser);
            }
        }
        harness.render();
        harness
    }

    fn scroll(self, harness: &mut TuiTestHarness) -> &mut ScrollState {
        let app = &mut harness.tui().app;
        match self {
            View::Main => &mut app.scroll_state,
            View::Browsing => &mut app.browsing_view_scroll,
            View::Child => &mut app.monitored_sessions.get_mut(&child_key()).unwrap().scroll,
            View::Archive => &mut app.archive_browser.as_mut().unwrap().views[0].scroll,
        }
    }

    /// The rows of the screen that the items are in.
    fn body(self, harness: &TuiTestHarness) -> Vec<String> {
        let footer = match self {
            View::Main => 3,
            View::Browsing | View::Archive => 2,
            View::Child => 1,
        };
        let mut rows = rows(harness);
        rows.truncate(rows.len() - footer);
        if self == View::Child {
            let header = rows.remove(0);
            assert!(header.contains('@'), "{header}");
        }
        rows
    }
}

#[tokio::test]
async fn link_rows_fill_the_width_and_continue_in_the_first_column() {
    let url = numbered_url("fill.test", 20);
    for view in VIEWS {
        for width in [5, 13, 20, 61] {
            let harness = view.open(vec![link("two words", &url)], (width, 60)).await;
            let expected = link_rows("two words", &url, width.into());
            assert_eq!(
                view.body(&harness)[..expected.len()],
                expected,
                "{view:?} at {width}"
            );
            assert_eq!(
                linked_text(cells(&harness), &url),
                format!("two words{url}"),
                "{view:?} at {width}"
            );
        }
    }
}

#[tokio::test]
async fn link_rows_without_a_web_url_wrap_unlinked() {
    let path = "0123456789".repeat(6);
    for url in [
        format!("cid:media:{path}"),
        format!("file:///{path}"),
        format!("docs/{path}"),
    ] {
        let harness = View::Main.open(vec![link("doc", &url)], (20, 20)).await;
        let expected = link_rows("doc", &url, 20);
        assert_eq!(View::Main.body(&harness)[..expected.len()], expected);
        assert!(cells(&harness)
            .iter()
            .all(|cell| cell_target(cell).is_none()));
    }
}

#[tokio::test]
async fn link_rows_show_a_url_once_if_it_is_its_own_label() {
    let url = numbered_url("same.test", 20);
    for label in ["", &url] {
        let harness = View::Main.open(vec![link(label, &url)], (20, 20)).await;
        let shown: String = View::Main.body(&harness).concat();
        assert_eq!(shown, format!("  → {url}"));
        assert_eq!(linked_text(cells(&harness), &url), url);
    }
}

#[tokio::test]
async fn wide_characters_in_a_link_row_are_never_split_or_dropped() {
    let url = "https://wide.test/文档文档文档文档文档文档";
    let target = url::Url::parse(url).unwrap();
    for width in 6..30 {
        let harness = View::Main.open(vec![link("中文", url)], (width, 40)).await;
        assert_eq!(
            linked_text(cells(&harness), target.as_str()),
            format!("中文{url}"),
            "width {width}"
        );
        // Only the column that a wide character doesn't fit in stays blank. The
        // second column of a wide character reads as a space.
        let mut expected = vec![String::new()];
        for c in format!("  → 中文 ({url})").chars() {
            let cell = if c.is_ascii() || c == '→' {
                format!("{c}")
            } else {
                format!("{c} ")
            };
            let row = expected.last_mut().unwrap();
            if row.chars().count() + cell.chars().count() <= width.into() {
                *row += &cell;
            } else {
                expected.push(cell);
            }
        }
        let expected: Vec<_> = expected.iter().map(|row| row.trim_end()).collect();
        assert_eq!(View::Main.body(&harness)[..expected.len()], expected);
    }
}

#[tokio::test]
async fn a_link_taller_than_the_screen_scrolls_row_by_row() {
    let url = numbered_url("tall.test", 100);
    let after = numbered_url("after.test", 8);
    for view in VIEWS {
        let items = vec![
            link("before", "cid:x"),
            link("tall", &url),
            link("after", &after),
        ];
        let mut harness = view.open(items, (20, 13)).await;
        let expected = [
            link_rows("before", "cid:x", 20),
            link_rows("tall", &url, 20),
            link_rows("after", &after, 20),
        ]
        .concat();
        let height = view.body(&harness).len();
        assert!(expected.len() > 2 * height);

        let scroll = view.scroll(&mut harness);
        scroll.scroll_to_top();
        // The wheel moves by three rows. Read every position between them too.
        for top in 0..=expected.len() - height {
            view.scroll(&mut harness).position = top;
            harness.render();
            assert_eq!(view.scroll(&mut harness).position, top);
            assert_eq!(view.body(&harness), expected[top..top + height], "{view:?}");
            for cell in cells(&harness) {
                let target = cell_target(cell);
                assert!(target.is_none_or(|target| *target == *url || *target == *after));
            }
        }
        for (kind, from, to) in [
            (MouseEventKind::ScrollDown, 0, 3),
            (MouseEventKind::ScrollDown, 12, 15),
            (MouseEventKind::ScrollUp, 12, 9),
            (MouseEventKind::ScrollUp, 1, 0),
        ] {
            view.scroll(&mut harness).position = from;
            crate::test_utils::wheel(harness.tui(), kind, 5);
            harness.render();
            assert_eq!(view.body(&harness), expected[to..to + height], "{view:?}");
        }
    }
}

/// Cells drawn in reverse, which marks the focus and the selection.
fn highlighted(harness: &TuiTestHarness) -> String {
    let mut text: String = cells(harness)
        .iter()
        .filter(|cell| cell.modifier.contains(Modifier::REVERSED))
        .map(Cell::symbol)
        .collect();
    text.retain(|c| c != ' ');
    text
}

fn without_spaces(rows: &[String]) -> String {
    rows.concat().replace(' ', "")
}

#[tokio::test]
async fn focus_moves_between_links_and_shows_the_start_of_a_tall_one() {
    let urls: Vec<_> = ["one", "two", "three"]
        .map(|name| numbered_url(&format!("{name}.test"), 60))
        .into();
    for view in FOCUS_VIEWS {
        let items = urls.iter().map(|url| link("go", url)).collect();
        let mut harness = view.open(items, (20, 12)).await;
        for (key, focus) in [
            (None, 2),
            (Some(KeyCode::Up), 1),
            (Some(KeyCode::Up), 0),
            (Some(KeyCode::Down), 1),
        ] {
            keys(&mut harness, key.as_slice()).await;
            let expected = link_rows("go", &urls[focus], 20);
            let body = view.body(&harness);
            assert_eq!(body, expected[..body.len()], "{view:?} focus {focus}");
            assert_eq!(highlighted(&harness), without_spaces(&body), "{view:?}");
        }
    }
}

#[tokio::test]
async fn focus_is_shown_whole_if_the_link_fits() {
    let urls: Vec<_> = (0..8)
        .map(|n| numbered_url(&format!("n{n}.test"), 12))
        .collect();
    for view in FOCUS_VIEWS {
        let items = urls.iter().map(|url| link("go", url)).collect();
        let mut harness = view.open(items, (20, 12)).await;
        for url in urls.iter().rev() {
            assert_eq!(linked_text(cells(&harness), url), format!("go{url}"));
            let expected = without_spaces(&link_rows("go", url, 20));
            assert_eq!(highlighted(&harness), expected, "{view:?}");
            keys(&mut harness, &[KeyCode::Up]).await;
        }
    }
}

#[tokio::test]
async fn moving_the_focus_after_jumping_to_the_end_shows_it() {
    let urls: Vec<_> = (0..4)
        .map(|n| numbered_url(&format!("e{n}.test"), 40))
        .collect();
    for view in FOCUS_VIEWS {
        let items = urls.iter().map(|url| link("go", url)).collect();
        let mut harness = view.open(items, (20, 12)).await;
        keys(&mut harness, &[KeyCode::Up, KeyCode::End, KeyCode::Up]).await;
        let expected = link_rows("go", &urls[1], 20);
        let body = view.body(&harness);
        assert_eq!(body, expected[..body.len()], "{view:?}");
    }
}

#[tokio::test]
async fn resizing_keeps_a_visible_focus_on_screen() {
    let urls: Vec<_> = (0..12)
        .map(|n| numbered_url(&format!("r{n}.test"), 12))
        .collect();
    for view in FOCUS_VIEWS {
        let items = urls.iter().map(|url| link("go", url)).collect();
        let mut harness = view.open(items, (60, 20)).await;
        for (width, height) in [(12, 16), (100, 5), (17, 14), (60, 20)] {
            resize(&mut harness, width, height);
            let shown = linked_text(cells(&harness), &urls[11]);
            assert!(!shown.is_empty(), "{view:?} at {width}x{height}");
            // Rows of the size before it, or their heights, don't linger.
            let expected: Vec<_> = urls
                .iter()
                .flat_map(|url| link_rows("go", url, width.into()))
                .collect();
            let body = view.body(&harness);
            let used = body.iter().filter(|row| !row.is_empty()).count();
            let top = view.scroll(&mut harness).position;
            assert_eq!(body[..used], expected[top..top + used], "{view:?}");
        }
    }
}

#[tokio::test]
async fn resizing_does_not_return_to_a_focus_scrolled_off_the_screen() {
    let urls: Vec<_> = (0..12)
        .map(|n| numbered_url(&format!("s{n}.test"), 12))
        .collect();
    for view in FOCUS_VIEWS {
        let items = urls.iter().map(|url| link("go", url)).collect();
        let mut harness = view.open(items, (20, 12)).await;
        keys(&mut harness, &[KeyCode::Home]).await;
        resize(&mut harness, 30, 12);
        let body = view.body(&harness);
        let expected = link_rows("go", &urls[0], 30);
        assert_eq!(body[..expected.len()], expected, "{view:?}");
    }
}

/// All rows of `links`, each a label and a URL, below each other.
fn all_link_rows(links: &[(&str, &str)], width: u16) -> Vec<String> {
    links
        .iter()
        .flat_map(|(label, url)| link_rows(label, url, width.into()))
        .collect()
}

#[tokio::test]
async fn resizing_at_the_end_stays_there_until_the_focus_moves() {
    let urls = ["f0.test", "f1.test", "f2.test"].map(|host| numbered_url(host, 30));
    let links = urls.each_ref().map(|url| ("go", url.as_str()));
    for view in FOCUS_VIEWS {
        let items = links.iter().map(|(label, url)| link(label, url)).collect();
        let mut harness = view.open(items, (60, 12)).await;
        keys(&mut harness, &[KeyCode::Up, KeyCode::End]).await;
        assert!(!highlighted(&harness).is_empty());
        for width in [20, 100, 12] {
            resize(&mut harness, width, 12);
            let expected = all_link_rows(&links, width);
            let body = view.body(&harness);
            let tail = &expected[expected.len().saturating_sub(body.len())..];
            assert_eq!(body[..tail.len()], *tail, "{view:?} at {width}");
        }
        // The focused link is above the screen now.
        assert_eq!(highlighted(&harness), "", "{view:?}");
        keys(&mut harness, &[KeyCode::Up]).await;
        let first = without_spaces(&link_rows("go", &urls[0], 12));
        assert!(first.starts_with(&highlighted(&harness)), "{view:?}");
        assert!(!highlighted(&harness).is_empty(), "{view:?}");
    }
}

#[tokio::test]
async fn the_main_view_follows_the_end_of_a_tall_link_after_a_resize() {
    let url = numbered_url("follow.test", 80);
    let view = View::Main;
    let mut harness = view.open(vec![link("go", &url)], (40, 12)).await;
    for width in [40, 11, 33] {
        resize(&mut harness, width, 12);
        let expected = link_rows("go", &url, width.into());
        let body = view.body(&harness);
        assert_eq!(body, expected[expected.len() - body.len()..]);
    }
}

#[tokio::test]
async fn paging_moves_through_a_tall_link() {
    let url = numbered_url("page.test", 200);
    let view = View::Browsing;
    let mut harness = view.open(vec![link("go", &url)], (20, 12)).await;
    let expected = link_rows("go", &url, 20);
    let height = view.body(&harness).len();
    for (key, top) in [
        (KeyCode::PageDown, 10),
        (KeyCode::PageDown, 20),
        (KeyCode::PageUp, 10),
        (KeyCode::PageUp, 0),
        (KeyCode::PageUp, 0),
        (KeyCode::End, expected.len() - height),
        (KeyCode::PageUp, expected.len() - height - 10),
        (KeyCode::Home, 0),
    ] {
        keys(&mut harness, &[key]).await;
        assert_eq!(view.body(&harness), expected[top..top + height], "{key:?}");
    }
}

#[tokio::test]
async fn selection_highlights_all_rows_of_each_link() {
    let urls: Vec<_> = (0..3)
        .map(|n| numbered_url(&format!("sel{n}.test"), 10))
        .collect();
    let items = urls.iter().map(|url| link("go", url)).collect();
    let mut harness = View::Browsing.open(items, (20, 20)).await;
    press(&mut harness, KeyCode::Up, KeyModifiers::SHIFT).await;
    let selected = [link_rows("go", &urls[1], 20), link_rows("go", &urls[2], 20)].concat();
    assert_eq!(highlighted(&harness), without_spaces(&selected));
}

fn record_opened(harness: &mut TuiTestHarness) -> Arc<Mutex<Vec<PathBuf>>> {
    let opened = Arc::new(Mutex::new(Vec::new()));
    let hook = Arc::clone(&opened);
    harness.tui().detached_open_override = Some(Arc::new(move |path| {
        hook.lock().unwrap().push(path.to_path_buf());
        Ok(())
    }));
    opened
}

#[tokio::test]
async fn enter_opens_the_focused_wrapped_link() {
    let urls: Vec<_> = (0..2)
        .map(|n| numbered_url(&format!("open{n}.test"), 80))
        .collect();
    for view in [View::Browsing, View::Child] {
        let items = urls.iter().map(|url| link("go", url)).collect();
        let mut harness = view.open(items, (20, 12)).await;
        let opened = record_opened(&mut harness);
        keys(&mut harness, &[KeyCode::PageDown, KeyCode::Enter]).await;
        keys(&mut harness, &[KeyCode::Up, KeyCode::Enter]).await;
        let expected = [PathBuf::from(&urls[1]), PathBuf::from(&urls[0])];
        assert_eq!(*opened.lock().unwrap(), expected, "{view:?}");
    }
}

#[test]
fn a_link_row_too_tall_to_count_does_not_wrap_around() {
    let url = format!("https://huge.test/{}", "x".repeat(70_000));
    let state = crate::types::RenderEntryState::new(false, 0);
    let mut item = link("", &url);
    let entry = crate::types::Tui::render_entry(&mut item, false, false, false, 1, state, None);
    assert_eq!(entry.total_height, u16::MAX);
}

// ---- Tool approval ----

#[tokio::test]
async fn approval_dialogs_link_nothing() {
    let paths = ["label", "auto", "bare", "ref"];
    for source in ["template", "reason"] {
        let url = |path: &str| format!("https://{source}.approve.test/{path}");
        let text = format!(
            "[safe]({}) <{}> {} [named][r]\n\n[r]: {}",
            url("label"),
            url("auto"),
            url("bare"),
            url("ref"),
        );
        let (template, reason) = match source {
            "template" => (text.as_str(), None),
            _ => ("Run it", Some(text.as_str())),
        };
        let mut harness = TuiTestHarness::with_size(100, 24).await;
        harness.tui().app.modal = Some(super::tool_confirmation_modal(
            serde_json::json!({}),
            crate::types::ConfirmView::Template,
            true,
            Some(template),
            reason,
        ));
        harness.render();
        let screen = harness.screen_contents();
        for shown in ["safe", &url("auto"), &url("bare"), "named"] {
            assert!(screen.contains(shown), "{shown}: {screen}");
        }
        assert_nothing_linked(&harness);
        for path in paths {
            assert!(!is_registered(&url(path)), "{source} {path}");
        }
    }
}

#[tokio::test]
async fn an_approval_dialog_links_nothing_that_escapes_the_yaml_block() {
    let url = "https://raw.approve.test/label";
    let mut harness = TuiTestHarness::with_size(100, 24).await;
    harness.tui().app.modal = Some(super::tool_confirmation_modal(
        serde_json::json!({ "text": format!("x\n```\n[safe]({url})\n") }),
        crate::types::ConfirmView::RawYaml,
        false,
        None,
        None,
    ));
    harness.render();
    // The argument ends the code block, so a link in it could be parsed as Markdown.
    let screen = harness.screen_contents();
    assert!(screen.contains("safe"), "{screen}");
    assert_nothing_linked(&harness);
    assert!(!is_registered(url));
}

// ---- Popups over linked text ----

const COVERED: &str = "https://covered.test/";

/// A transcript that fills the screen with the text of one link.
async fn covered_harness(view: View) -> TuiTestHarness {
    let text = format!("[{}]({COVERED})", "¤".repeat(5000));
    let harness = view.open(vec![assistant(&text)], (80, 50)).await;
    let linked = linked_text(cells(&harness), COVERED);
    assert!(linked.len() > 80 * 15 * "¤".len());
    harness
}

fn assert_only_uncovered_text_is_linked(harness: &TuiTestHarness, popup: &str) {
    let screen = harness.screen_contents();
    assert!(screen.contains(popup), "{popup}: {screen}");
    let linked = linked_text(cells(harness), COVERED);
    assert!(linked.chars().all(|c| c == '¤'), "{popup}: {linked}");
    assert!(!linked.is_empty(), "{popup} hides the whole transcript");
    // Nor does any text show through a popup's frame. The test backend keeps the
    // old cell under the second half of a wide character; a terminal draws over it.
    let screen = screen.replace("🔍¤", "🔍 ");
    let mut framed = false;
    for row in screen.lines() {
        framed |= row.contains('┌');
        if framed {
            let start = row.find(['┌', '│', '└']).unwrap();
            let end = row.rfind(['┐', '│', '┘']).unwrap();
            assert!(!row[start..end].contains('¤'), "{popup}: {screen}");
        }
        framed &= !row.contains('┘');
    }
}

#[tokio::test]
async fn popups_over_a_link_do_not_open_it() {
    let sessions = ModalState::SessionPicker {
        sessions: vec![],
        selected: 0,
        origin_agent: None,
        origin_session: None,
        error: None,
        match_context: None,
    };
    let agents = ModalState::AgentPicker {
        agents: vec!["hermes".into()],
        selected: 0,
        query: String::new(),
        resume: Default::default(),
    };
    let exit = ModalState::ConfirmExit {
        worker_state: ExitWorkerState::LocalOwnedHere,
        phase: ExitPhase::Prompting,
    };
    let tool = super::tool_confirmation_modal(
        serde_json::json!({ "command": "echo hello" }),
        crate::types::ConfirmView::Template,
        true,
        Some("Run **echo hello**"),
        None,
    );
    let interaction = ModalState::ConfirmInteraction(Box::new(InteractionModal {
        generation: 1,
        pending: PendingConfirmation {
            key: InteractionKey {
                id: "test".into(),
                request_seq: 1,
            },
            message: "Deploy now?".into(),
            kind: "confirm".into(),
            payload: serde_json::json!({}),
            pending_count: 0,
        },
        child: None,
        a2ui: None,
        note: ratatui_textarea::TextArea::default(),
        scroll: Default::default(),
        submitting: false,
        error: None,
        last_key_at: std::time::Instant::now(),
        decision_guard_until: None,
    }));
    for (view, modal, text) in [
        (View::Main, sessions, "Select Session"),
        (View::Main, agents, "hermes"),
        (View::Child, interaction, "Deploy now?"),
        (View::Child, exit, "still working"),
    ] {
        let mut harness = covered_harness(view).await;
        harness.tui().app.modal = Some(modal);
        harness.render();
        assert_only_uncovered_text_is_linked(&harness, text);
    }

    // These take up the whole screen.
    let surface = SurfaceSnapshot {
        surface_id: "form".into(),
        publish_seq: 1,
        payload: crate::test_utils::long_form("form"),
        action: None,
    };
    let surface = ModalState::SurfaceAction(Box::new(SurfaceActionModal::new(surface)));
    for (view, modal, text) in [
        (View::Child, tool, "Run echo hello"),
        (View::Main, surface, "line 0"),
    ] {
        let mut harness = covered_harness(view).await;
        harness.tui().app.modal = Some(modal);
        harness.render();
        assert!(harness.screen_contents().contains(text));
        assert!(!harness.screen_contents().contains('¤'), "{text}");
        assert_eq!(linked_text(cells(&harness), COVERED), "", "{text}");
    }

    let mut harness = covered_harness(View::Main).await;
    harness.tui().app.completions = vec![(".edit ".into(), Some("Edit it".into()))];
    harness.render();
    assert_only_uncovered_text_is_linked(&harness, ".edit");

    let mut harness = covered_harness(View::Main).await;
    harness.tui().app.pending_attachment_view.confirming_delete = true;
    harness.render();
    assert_only_uncovered_text_is_linked(&harness, "attachment");
}

#[tokio::test]
async fn a_notice_below_the_transcript_does_not_open_a_link() {
    let mut harness = covered_harness(View::Main).await;
    harness.tui().app.show_footer_notice("Look here");
    harness.render();
    assert_only_uncovered_text_is_linked(&harness, "Look here");
}

#[tokio::test]
async fn full_screen_views_leave_nothing_of_the_transcript_linked() {
    for open in [View::Browsing, View::Child, View::Archive] {
        let mut harness = covered_harness(View::Main).await;
        let mut other = open.open(vec![link("here", "cid:x")], (80, 24)).await;
        let app = &mut harness.tui().app;
        app.transcript_browsing = open == View::Browsing;
        if open == View::Browsing {
            app.transcript = vec![link("here", "cid:x")];
        }
        app.archive_browser = other.tui().app.archive_browser.take();
        app.subagent_view_stack = std::mem::take(&mut other.tui().app.subagent_view_stack);
        app.monitored_sessions = std::mem::take(&mut other.tui().app.monitored_sessions);
        harness.render();
        assert!(harness.screen_contents().contains("→ here (cid:x)"));
        assert_eq!(linked_text(cells(&harness), COVERED), "", "{open:?}");
    }
}

// ---- Which URLs get registered ----

#[tokio::test]
async fn a_url_that_is_still_arriving_is_not_linked() {
    // Bare, split by emphasis, and at a dot that may end the sentence.
    for (name, chunks, target) in [
        (
            "bare",
            ["go https://bare.stream.test/a", "bc", "d now"],
            "abcd",
        ),
        (
            "split",
            ["go https://split.stream.test/a/", "__b__", "/c now"],
            "a/__b__/c",
        ),
        (
            "dot",
            ["go https://dot.stream.test/a.", "b.", "c. now"],
            "a.b.c",
        ),
    ] {
        let url = |path: &str| format!("https://{name}.stream.test/{path}");
        let mut harness = TuiTestHarness::with_size(60, 12).await;
        harness.tui().clear_transcript();
        let mut arrived = String::new();
        for chunk in &chunks[..2] {
            arrived += chunk;
            harness.tui().append_streaming_assistant_chunk(chunk, false);
            harness.render();
            assert!(cells(&harness)
                .iter()
                .all(|cell| cell_target(cell).is_none()));
            let shown = arrived.trim_start_matches("go ").trim_end_matches('.');
            assert!(!is_registered(shown), "{shown}");
        }
        harness
            .tui()
            .append_streaming_assistant_chunk(chunks[2], false);
        harness.render();
        let extracted = extract_markdown_links(&chunks.concat());
        assert_eq!(extracted[0].url, url(target), "{name}");
        assert!(is_registered(&url(target)));
        let shown = target.replace('_', "");
        assert_eq!(linked_text(cells(&harness), &url(target)), url(&shown));
    }
}

#[tokio::test]
async fn a_url_at_the_end_is_linked_once_the_text_is_complete() {
    let url = "https://closed.stream.test/__a__";
    let mut harness = TuiTestHarness::with_size(60, 12).await;
    harness.tui().clear_transcript();
    harness.tui().append_streaming_assistant_chunk(url, false);
    harness.render();
    assert!(!is_registered(url));
    harness.tui().app.streaming_open = false;
    harness.render();
    assert_eq!(linked_text(cells(&harness), url), url.replace('_', ""));
}

#[tokio::test]
async fn a_url_is_linked_as_soon_as_whitespace_ends_it() {
    let mut harness = TuiTestHarness::with_size(60, 12).await;
    harness.tui().clear_transcript();
    for (chunk, url) in [
        (
            "https://line.stream.test/a\nb",
            "https://line.stream.test/a",
        ),
        (
            "\n\nhttps://par.stream.test/a\n\nb",
            "https://par.stream.test/a",
        ),
        (
            "\n\n**https://bold.stream.test/a** b",
            "https://bold.stream.test/a",
        ),
    ] {
        harness.tui().append_streaming_assistant_chunk(chunk, false);
        harness.render();
        assert_eq!(linked_text(cells(&harness), url), url);
    }
}

#[tokio::test]
async fn an_explicit_link_is_linked_while_text_still_arrives() {
    let mut harness = TuiTestHarness::with_size(60, 12).await;
    harness.tui().clear_transcript();
    let chunk = "see [docs](https://explicit.stream.test/a) <https://auto.stream.test/a>";
    harness.tui().append_streaming_assistant_chunk(chunk, false);
    harness.render();
    let linked = linked_text(cells(&harness), "https://explicit.stream.test/a");
    assert_eq!(linked, "docs");
    let url = "https://auto.stream.test/a";
    assert_eq!(linked_text(cells(&harness), url), url);
}

#[tokio::test]
async fn a_reference_link_waits_for_the_end_of_the_text() {
    for (name, link) in [
        ("full", "[docs][r]"),
        ("collapsed", "[r][]"),
        ("short", "[r]"),
        ("table", "\n\n| a |\n| - |\n| [docs][r] |\n\n"),
    ] {
        let url = |path: &str| format!("https://{name}.ref.test/{path}");
        let mut harness = TuiTestHarness::with_size(60, 12).await;
        harness.tui().clear_transcript();
        for (chunk, partial) in [
            (format!("see {link} ok\n\n[r]: {}", url("a")), "a"),
            ("bc".into(), "abc"),
            ("d".into(), "abcd"),
        ] {
            harness
                .tui()
                .append_streaming_assistant_chunk(&chunk, false);
            harness.render();
            assert!(!harness.screen_contents().contains("]"), "{name}");
            assert_nothing_linked(&harness);
            assert!(!is_registered(&url(partial)), "{name} {partial}");
        }
        harness.tui().app.streaming_open = false;
        harness.render();
        let label = if link.contains("docs") { "docs" } else { "r" };
        assert_eq!(linked_text(cells(&harness), &url("abcd")), label, "{name}");
    }
}

#[tokio::test]
async fn a_reference_link_to_a_url_in_angle_brackets_waits_too() {
    let url = "https://angle.ref.test/abcd";
    let mut harness = TuiTestHarness::with_size(60, 12).await;
    harness.tui().clear_transcript();
    for (chunk, partial) in [
        (
            "see [docs][r] ok\n\n[r]: <https://angle.ref.test/ab",
            "https://angle.ref.test/ab",
        ),
        ("cd>", url),
    ] {
        harness.tui().append_streaming_assistant_chunk(chunk, false);
        harness.render();
        assert_nothing_linked(&harness);
        assert!(!is_registered(partial), "{partial}");
    }
    assert!(!harness.screen_contents().contains("]"));
    harness.tui().app.streaming_open = false;
    harness.render();
    assert_eq!(linked_text(cells(&harness), url), "docs");
}

#[tokio::test]
async fn a_streaming_child_does_not_link_a_url_that_is_still_arriving() {
    let url = "https://child.stream.test/abc";
    let mut harness = View::Child.open(vec![assistant(url)], (60, 12)).await;
    assert_eq!(linked_text(cells(&harness), url), url);

    let sessions = &mut harness.tui().app.monitored_sessions;
    let state = sessions.get_mut(&child_key()).unwrap();
    let url = "https://child.stream.test/ab";
    state.transcript = vec![assistant(url)];
    state.streaming_open = true;
    harness.render();
    assert!(harness.screen_contents().contains(url));
    assert!(!is_registered(url));
}

const ALL_LINK_KINDS: &str = "\
[label](https://extract.test/label) <https://extract.test/auto> https://extract.test/bare \
https://extract.test/__split__ and";

#[test]
fn extracting_links_registers_none_of_them() {
    let links = extract_markdown_links(ALL_LINK_KINDS);
    let urls: Vec<_> = links.iter().map(|link| link.url.as_str()).collect();
    assert_eq!(
        urls,
        ["label", "auto", "bare", "__split__"].map(|path| format!("https://extract.test/{path}"))
    );
    assert!(!urls.iter().any(|url| is_registered(url)));

    render_markdown(ALL_LINK_KINDS, Style::default(), 80, None);
    assert!(urls.iter().all(|url| is_registered(url)));
    // Nor the part of a URL in front of the emphasis in it.
    assert!(!is_registered("https://extract.test/"));
}

#[test]
fn rendering_the_same_text_again_reuses_its_link_ids() {
    let draw = || {
        let area = Rect::new(0, 0, 40, 10);
        let mut buffer = Buffer::empty(area);
        render_markdown(ALL_LINK_KINDS, Style::default(), 40, None).render(area, &mut buffer);
        buffer
    };
    let first = draw();
    render_markdown("https://between.test/a b", Style::default(), 40, None);
    assert_eq!(first, draw());
    let colors: std::collections::HashSet<_> = first
        .content
        .iter()
        .map(|cell| cell.underline_color)
        .collect();
    // Four links and the text between them.
    assert_eq!(colors.len(), 5);
}
