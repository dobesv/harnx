//! Scrolling checks for the dialogs that show an A2UI form.

use crate::types::Tui;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use pretty_assertions::assert_eq;
use ratatui::backend::TestBackend;
use ratatui::Terminal;

const FORM_LINES: usize = 60;
/// Leaves the forms fewer body rows than the 10 that other views page by.
const SHORT_SCREEN: (u16, u16) = (120, 12);

/// A form of numbered lines, too long for any test screen.
pub(crate) fn long_form(surface_id: &str) -> serde_json::Value {
    let text: Vec<_> = (0..FORM_LINES).map(|n| format!("line {n}")).collect();
    serde_json::json!({
        "version": "1.0",
        "createSurface": {
            "surfaceId": surface_id,
            "components": [
                { "id": "root", "component": "Column", "children": ["text", "ok_label", "ok"] },
                { "id": "text", "component": "Text", "text": text.join("\n") },
                { "id": "ok_label", "component": "Text", "text": "OK" },
                { "id": "ok", "component": "Button", "child": "ok_label",
                  "action": { "event": { "name": "ok" } } }
            ]
        }
    })
}

pub(crate) fn drawn_rows(tui: &mut Tui, (width, height): (u16, u16)) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| tui.draw(frame)).unwrap();
    let cells = &terminal.backend().buffer().content;
    cells
        .chunks(usize::from(width))
        .map(|row| row.iter().map(|cell| cell.symbol()).collect())
        .collect()
}

pub(crate) fn wheel(tui: &mut Tui, kind: MouseEventKind, row: u16) {
    tui.handle_mouse(MouseEvent {
        kind,
        column: 5,
        row,
        modifiers: KeyModifiers::NONE,
    });
}

/// What a dialog showing [`long_form`] has on screen.
#[derive(Debug)]
pub(crate) struct ShownForm {
    pub lines: Vec<usize>,
    /// Whether it says that there is more above and below.
    pub more: (bool, bool),
}

pub(crate) fn shown_form(tui: &mut Tui) -> ShownForm {
    let rows = drawn_rows(tui, SHORT_SCREEN);
    let line = |row: &String| {
        let row = row.trim_matches(['│', ' ']);
        row.strip_prefix("line ")?.parse().ok()
    };
    let contains = |text| rows.iter().any(|row| row.contains(text));
    ShownForm {
        lines: rows.iter().filter_map(line).collect(),
        more: (contains("↑ more"), contains("↓ more")),
    }
}

async fn page(tui: &mut Tui, code: KeyCode) -> ShownForm {
    let key = KeyEvent::new(code, KeyModifiers::NONE);
    tui.handle_key(key).await.unwrap();
    shown_form(tui)
}

/// Page the open [`long_form`] dialog to its end and back. Leaves it at the top.
pub(crate) async fn assert_form_pages(tui: &mut Tui) {
    let first = shown_form(tui);
    let height = first.lines.len();
    assert!((2..10).contains(&height), "{first:?}");
    assert_eq!(first.lines, Vec::from_iter(0..height));
    assert_eq!(first.more, (false, true));

    let second = page(tui, KeyCode::PageDown).await;
    assert_eq!(second.lines, Vec::from_iter(height..2 * height));
    assert_eq!(second.more, (true, true));

    let back = page(tui, KeyCode::PageUp).await;
    assert_eq!(back.lines, first.lines);
    assert_eq!(back.more, (false, true));

    for _ in 0..FORM_LINES {
        page(tui, KeyCode::PageDown).await;
    }
    let last = shown_form(tui);
    assert_eq!(last.lines.last(), Some(&(FORM_LINES - 1)));
    assert_eq!(last.more, (true, false));

    for _ in 0..FORM_LINES {
        page(tui, KeyCode::PageUp).await;
    }
    assert_eq!(shown_form(tui).lines, first.lines);
}
