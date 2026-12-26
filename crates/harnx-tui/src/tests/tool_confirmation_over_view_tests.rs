//! A tool confirmation that arrives while a full-screen view is open is drawn
//! over the whole view.

use super::{test_config, tool_confirmation_modal};
use crate::test_utils::{drawn_rows, wheel};
use crate::types::{ConfirmView, TranscriptItem, Tui};
use crossterm::event::MouseEventKind::{ScrollDown, ScrollUp};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use pretty_assertions::assert_eq;

const SIZE: (u16, u16) = (80, 24);

async fn press(tui: &mut Tui, code: KeyCode) {
    let key = KeyEvent::new(code, KeyModifiers::NONE);
    tui.handle_key(key).await.unwrap();
}

/// The first and the last argument that the dialog shows.
fn shown_arguments(tui: &mut Tui) -> (usize, usize) {
    let rows = drawn_rows(tui, SIZE);
    assert!(rows[0].contains("Tool confirmation"), "{rows:?}");
    let mut arguments = rows.iter().filter_map(|row| {
        let (_, rest) = row.split_once("argument_")?;
        rest.get(..2)?.parse().ok()
    });
    let first = arguments.next().expect("an argument");
    (first, arguments.next_back().expect("another argument"))
}

#[tokio::test]
async fn tool_confirmation_scrolls_instead_of_the_view_behind_it() {
    let mut tui = Tui::init(&test_config()).await.unwrap();
    for n in 0..60 {
        tui.app.transcript.push(TranscriptItem::UserText {
            text: format!("message {n}"),
            seq: None,
            timestamp: None,
        });
    }
    press(&mut tui, KeyCode::Esc).await;
    assert!(tui.app.transcript_browsing && tui.app.transcript_focus.is_some());
    let view = drawn_rows(&mut tui, SIZE);

    let arguments: serde_json::Map<_, _> = (0..60)
        .map(|n| (format!("argument_{n:02}"), n.into()))
        .collect();
    tui.app.modal = Some(tool_confirmation_modal(
        arguments.into(),
        ConfirmView::RawYaml,
        false,
        None,
        None,
    ));

    let (first, last) = shown_arguments(&mut tui);
    assert_eq!(first, 0);
    press(&mut tui, KeyCode::PageDown).await;
    let paged = shown_arguments(&mut tui);
    assert_eq!(paged.1, last + 10);
    assert_eq!(shown_arguments(&mut tui), paged, "drawn again");

    // The wheel works from any row: the dialog covers the screen.
    for row in [0, 12, 23] {
        wheel(&mut tui, ScrollDown, row);
        let wheeled = shown_arguments(&mut tui);
        assert_eq!(wheeled, (paged.0 + 3, paged.1 + 3), "row {row}");
        assert_eq!(shown_arguments(&mut tui), wheeled, "row {row}, drawn again");
        wheel(&mut tui, ScrollUp, row);
        assert_eq!(shown_arguments(&mut tui), paged, "row {row}");
    }
    press(&mut tui, KeyCode::PageUp).await;
    assert_eq!(shown_arguments(&mut tui), (first, last));

    tui.app.modal = None;
    assert_eq!(drawn_rows(&mut tui, SIZE), view);
    wheel(&mut tui, ScrollUp, 0);
    assert_ne!(drawn_rows(&mut tui, SIZE), view, "the view can scroll");
}

#[tokio::test]
async fn a_long_tool_confirmation_shows_its_scrollbar_over_the_border() {
    let mut tui = Tui::init(&test_config()).await.unwrap();
    tui.app.modal = Some(tool_confirmation_modal(
        serde_json::json!({ "text": "line\n".repeat(60) }),
        ConfirmView::RawYaml,
        false,
        None,
        None,
    ));
    let rows = drawn_rows(&mut tui, SIZE);
    let edge: String = rows.iter().filter_map(|row| row.chars().last()).collect();
    assert!(edge.contains("↑█") && edge.contains("║↓"), "{edge}");
}
