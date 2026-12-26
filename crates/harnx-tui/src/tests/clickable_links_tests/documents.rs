//! Links in the viewer for `cid:` documents.

use super::*;
use pretty_assertions::assert_eq;

const DOC_URL: &str = "cid:plan:_/session/doc";

async fn open_doc(text: &str, size: (u16, u16)) -> TuiTestHarness {
    let mut harness = TuiTestHarness::with_size(size.0, size.1).await;
    let links = extract_markdown_links(text);
    harness.tui().show_cid_document(CidDocView {
        url: DOC_URL.into(),
        title: "Doc".into(),
        text: text.into(),
        focused_link: (!links.is_empty()).then_some(0),
        links,
    });
    harness.render();
    harness
}

fn links_to(urls: &[impl std::fmt::Display]) -> String {
    let links: Vec<_> = urls.iter().map(|url| format!("[go]({url})")).collect();
    links.join(" ")
}

/// Checks that the start of the row for `url` is on screen and has the focus.
fn assert_start_focused(harness: &TuiTestHarness, url: &str, width: usize) {
    let shown = highlighted(harness);
    let row = without_spaces(&link_rows("go", url, width));
    assert!(!shown.is_empty() && row.starts_with(&shown), "{shown}");
}

/// The rows between the title and the bottom border.
fn doc_rows(harness: &TuiTestHarness) -> Vec<String> {
    let mut rows = rows(harness);
    rows.truncate(rows.len() - 2);
    rows.split_off(2)
}

#[tokio::test]
async fn document_link_rows_use_the_whole_width_and_the_body_keeps_its_margins() {
    let url = numbered_url("doc.test", 30);
    let text = format!("Body text that wraps [guide]({url}) here.");
    let mut harness = open_doc(&text, (24, 30)).await;
    let shown = doc_rows(&harness);
    let heading = shown.iter().position(|row| row == "  Links").unwrap();
    for row in shown[..heading].iter().filter(|row| !row.is_empty()) {
        assert!(row.starts_with("  ") && !row.starts_with("   "), "{row}");
        assert!(row.len() <= 24 - 3, "{row}");
    }
    let expected = link_rows("guide", &url, 24);
    assert_eq!(shown[heading + 1..][..expected.len()], expected);
    // Once in the body, once in the link row.
    assert_eq!(
        linked_text(cells(&harness), &url),
        format!("guideguide{url}")
    );

    // The link rows cover the scrollbar's column; the other rows keep it.
    resize(&mut harness, 24, 9);
    keys(&mut harness, &[KeyCode::Home]).await;
    let screen = rows(&harness);
    assert_eq!(screen[2].chars().last(), Some('↑'), "{screen:?}");
    keys(&mut harness, &[KeyCode::End]).await;
    let shown = doc_rows(&harness);
    let (last, full) = shown.split_last().unwrap();
    assert_eq!(
        full,
        &expected[expected.len() - shown.len()..][..full.len()]
    );
    assert_eq!(*last, format!("{:23}↓", expected.last().unwrap()));
}

#[tokio::test]
async fn focusing_a_document_link_scrolls_only_if_part_of_it_is_hidden() {
    let urls: Vec<_> = (0..6)
        .map(|n| numbered_url(&format!("d{n}.test"), 12))
        .collect();
    let text = format!("{}\n\n{}", "word ".repeat(200), links_to(&urls));
    let mut harness = open_doc(&text, (30, 16)).await;
    // Opening the document leaves it at the top, with the first link focused.
    assert_eq!(harness.tui().app.detail_view_scroll.position, 0);

    let mut moved = 0;
    for focus in [1, 2, 3, 4, 5, 0, 5, 4] {
        let before = harness.tui().app.detail_view_scroll.position;
        let hidden = needs_scroll_to_show(&urls[focus], &harness);
        let current = harness.tui().app.doc_view.as_ref().unwrap().focused_link;
        let forward = current.is_some_and(|current| (current + 1) % urls.len() == focus);
        let key = if forward { KeyCode::Tab } else { KeyCode::Up };
        keys(&mut harness, &[key]).await;
        let view = harness.tui().app.doc_view.as_ref().unwrap();
        assert_eq!(view.focused_link, Some(focus));
        let expected = without_spaces(&link_rows("go", &urls[focus], 30));
        assert_eq!(highlighted(&harness), expected);
        let after = harness.tui().app.detail_view_scroll.position;
        assert_eq!(before != after, hidden, "focus {focus}");
        moved += usize::from(hidden);
    }
    assert!((1..8).contains(&moved), "{moved}");
}

/// Whether focusing the row for `url` has to scroll: some of it isn't drawn.
fn needs_scroll_to_show(url: &str, harness: &TuiTestHarness) -> bool {
    !doc_rows(harness)
        .concat()
        .contains(&format!("→ go ({url})"))
}

#[tokio::test]
async fn enter_opens_the_focused_document_link() {
    let url = numbered_url("docopen.test", 60);
    let mut harness = open_doc(&format!("[a](cid:a) [b]({url})"), (30, 12)).await;
    let opened = record_opened(&mut harness);
    keys(&mut harness, &[KeyCode::Tab, KeyCode::Enter]).await;
    assert_eq!(*opened.lock().unwrap(), [PathBuf::from(url)]);
}

#[tokio::test]
async fn resizing_a_document_keeps_the_focused_link_on_screen() {
    let url = numbered_url("docsize.test", 20);
    let text = format!("{}\n\n{}", "word ".repeat(200), links_to(&[&url]));
    let mut harness = open_doc(&text, (60, 20)).await;
    keys(&mut harness, &[KeyCode::Tab]).await;
    for (width, height) in [(20, 12), (90, 16), (25, 14)] {
        resize(&mut harness, width, height);
        let expected = without_spaces(&link_rows("go", &url, width.into()));
        let shown = highlighted(&harness);
        assert!(!shown.is_empty() && expected.contains(&shown), "{shown}");
    }
}

#[tokio::test]
async fn resizing_a_document_at_the_end_stays_there_until_the_focus_moves() {
    let urls = ["g0.test", "g1.test", "g2.test"].map(|host| numbered_url(host, 30));
    let links = urls.each_ref().map(|url| ("go", url.as_str()));
    let text = links_to(&urls);
    let mut harness = open_doc(&text, (60, 14)).await;
    keys(&mut harness, &[KeyCode::Tab, KeyCode::End]).await;
    resize(&mut harness, 12, 14);
    // The scrollbar shows in the rows that a link doesn't fill.
    let mut shown = doc_rows(&harness);
    for row in &mut shown {
        row.truncate(row.trim_end_matches(['↑', '↓', '█', '║', ' ']).len());
    }
    let expected = all_link_rows(&links, 12);
    assert_eq!(shown, expected[expected.len() - shown.len()..]);
    assert_eq!(highlighted(&harness), "");

    keys(&mut harness, &[KeyCode::Up]).await;
    assert_start_focused(&harness, &urls[0], 12);

    // After the focus moved, a resize keeps it on screen, even if it moved to a
    // link that was already visible at the end.
    resize(&mut harness, 60, 14);
    keys(&mut harness, &[KeyCode::End, KeyCode::Tab]).await;
    let second = without_spaces(&link_rows("go", &urls[1], 60));
    assert_eq!(highlighted(&harness), second);
    resize(&mut harness, 12, 14);
    let shown = highlighted(&harness);
    assert!(!shown.is_empty() && second.contains(&shown), "{shown}");
}

#[tokio::test]
async fn resizing_a_very_narrow_document_keeps_the_focused_link_on_screen() {
    // The body is one column wide at each of these sizes.
    let urls = ["n0.test", "n1.test"].map(|host| numbered_url(host, 10));
    let text = links_to(&urls);
    let mut harness = open_doc(&text, (4, 12)).await;
    keys(&mut harness, &[KeyCode::Tab]).await;
    for width in [2, 4, 3] {
        resize(&mut harness, width, 12);
        let expected = without_spaces(&link_rows("go", &urls[1], width.into()));
        let shown = highlighted(&harness);
        assert!(
            !shown.is_empty() && expected.contains(&shown),
            "{width}: {shown}"
        );
    }
}

#[tokio::test]
async fn document_focus_shows_the_start_of_a_link_taller_than_the_screen() {
    let urls = ["t0.test", "t1.test", "t2.test"].map(|host| numbered_url(host, 120));
    let text = links_to(&urls);
    let mut harness = open_doc(&text, (20, 14)).await;
    for (key, focus) in [
        (KeyCode::Tab, 1),
        (KeyCode::Tab, 2),
        (KeyCode::Tab, 0),
        (KeyCode::Up, 2),
        (KeyCode::Up, 1),
        (KeyCode::Down, 2),
        (KeyCode::BackTab, 1),
    ] {
        // Focusing it shows the start even when its middle is on screen.
        keys(&mut harness, &[key]).await;
        let shown = doc_rows(&harness);
        let expected = link_rows("go", &urls[focus], 20);
        assert_eq!(shown, expected[..shown.len()], "{key:?} to {focus}");
        assert_eq!(highlighted(&harness), without_spaces(&shown));
    }
    // It can be read to its end, and the focus stays on it.
    keys(&mut harness, &[KeyCode::PageDown]).await;
    let shown = doc_rows(&harness);
    assert_eq!(shown, link_rows("go", &urls[1], 20)[10..][..shown.len()]);
    let opened = record_opened(&mut harness);
    keys(&mut harness, &[KeyCode::Enter]).await;
    assert_eq!(*opened.lock().unwrap(), [PathBuf::from(&urls[1])]);
}

#[tokio::test]
async fn the_document_scrollbar_covers_no_cell_of_a_link_row() {
    let is_scrollbar = |symbol: &str| ["↑", "↓", "█", "║"].contains(&symbol);
    // The last column holds, in turn: a space in the label, the space before the
    // URL, and the second half of an emoji whose width comes from a selector.
    for label in [
        "fifteen chars a cd",
        "fifteen chars a",
        "fourteen chars⚠️ x",
    ] {
        let row = format!("  → {label} (");
        let text = format!("[{label}](https://bar.test/) {}", "word ".repeat(60));
        let mut harness = open_doc(&text, (20, 9)).await;
        let mut link_rows = 0;
        let mut bar_rows = 0;
        for position in 0..=harness.tui().app.detail_view_scroll.last_max_position {
            harness.tui().app.detail_view_scroll.position = position;
            harness.render();
            for line in cells(&harness).chunks(20) {
                let under_bar = line[19].symbol();
                if line[2].symbol() != "→" {
                    bar_rows += usize::from(is_scrollbar(under_bar));
                    continue;
                }
                link_rows += 1;
                assert_eq!(under_bar, " ", "{label:?} at {position}");
                let shown: String = line.iter().map(Cell::symbol).collect();
                let whole = shown.trim_end().trim_end_matches('(').trim_end();
                assert!(row.starts_with(whole), "{shown:?}");
            }
        }
        assert!(link_rows > 1 && bar_rows > 5, "{link_rows} {bar_rows}");
    }
}
