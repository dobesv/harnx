//! Hyperlinks in rendered markdown and in the `→` rows of the transcript.

use super::*;
use crate::markdown_render::{render_markdown, RenderedEntry};
use crate::types::{RenderEntryState, TranscriptItem, Tui};
use pretty_assertions::assert_eq;
use ratatui_widget_scrolling::ScrollState;

const A: &str = "https://a.test/x";
const B: &str = "https://b.test/y";

/// Everything `entry` prints, in order. Wrapped text of one link is joined.
/// Unlinked text loses its spaces: ratatui doesn't print a blank cell that was
/// blank before.
fn printed(entry: RenderedEntry, width: u16) -> Vec<Printed> {
    let mut screen = Screen::new(width, entry.total_height, true);
    join(screen.draw(|frame| frame.render_widget(entry, frame.area())))
}

fn long_url() -> String {
    format!("https://a.test/{}", "0123456789".repeat(6))
}

fn join(printed: Vec<Printed>) -> Vec<Printed> {
    let mut joined: Vec<Printed> = Vec::new();
    for mut part in printed {
        if part.target.is_none() {
            part.text.retain(|c| c != ' ');
        }
        match joined.last_mut() {
            Some(last) if last.target == part.target => last.text += &part.text,
            _ if part.target.is_none() && part.text.is_empty() => {}
            _ => joined.push(part),
        }
    }
    joined
}

fn markdown(text: &str, width: u16) -> Vec<Printed> {
    printed(render_markdown(text, Style::default(), width, None), width)
}

fn link_row(text: &str, url: &str, width: u16) -> RenderedEntry {
    let mut item = TranscriptItem::MarkdownLink {
        text: text.into(),
        url: url.into(),
    };
    let state = RenderEntryState::new(false, 0);
    Tui::render_entry(&mut item, false, false, false, width, state, None)
}

#[test]
fn markdown_links_print_their_text_inside_the_full_target() {
    for (text, expected) in [
        (
            "see [docs](https://a.test/x), ok",
            vec![plain("see"), linked(A, "docs"), plain(",ok")],
        ),
        (
            "see [docs][ref] ok\n\n[ref]: https://a.test/x \"Title\"",
            vec![plain("see"), linked(A, "docs"), plain("ok")],
        ),
        (
            "see <https://a.test/x> ok",
            vec![plain("see"), linked(A, A), plain("ok")],
        ),
        (
            "see https://a.test/x. ok",
            vec![plain("see"), linked(A, A), plain(".ok")],
        ),
        (
            "[one](https://a.test/x)[two](https://b.test/y)",
            vec![linked(A, "one"), linked(B, "two")],
        ),
        (
            "[文档 中文](https://a.test/x)吧",
            vec![linked(A, "文档 中文"), plain("吧")],
        ),
        (
            "- [one](https://a.test/x)\n  1. https://b.test/y",
            vec![plain("-"), linked(A, "one"), plain("1."), linked(B, B)],
        ),
        (
            "> [one](https://a.test/x) https://b.test/y",
            vec![plain("│"), linked(A, "one"), linked(B, B)],
        ),
        (
            "[run `a b` *very **now***](https://a.test/x) `c`",
            vec![linked(A, "run a b very now"), plain("c")],
        ),
        (
            "`https://a.test/x`\n\n```\nhttps://a.test/x\n```",
            vec![plain(&format!("{A}{A}"))],
        ),
    ] {
        assert_eq!(markdown(text, 60), expected, "{text}");
    }
}

#[test]
fn headings_print_links() {
    for level in 1..=6 {
        let marks = "#".repeat(level);
        let text = format!("{marks} See [docs]({A}) or {B}");
        let links: Vec<_> = markdown(&text, 60)
            .into_iter()
            .filter(|part| part.target.is_some())
            .collect();
        assert_eq!(links, [linked(A, "docs"), linked(B, B)], "{text}");
    }
}

#[test]
fn table_cells_print_links_without_the_table_around_them() {
    let text = format!("| Name | Where |\n|---|---|\n| [docs]({A}) | {B} |\n| `c` | end |");
    let printed: Vec<_> = markdown(&text, 60)
        .into_iter()
        .map(|part| Printed {
            text: part
                .text
                .replace(['│', '┌', '─', '┬', '┐', '├', '┼', '┤', '└', '┴', '┘'], ""),
            ..part
        })
        .filter(|part| !part.text.is_empty())
        .collect();
    assert_eq!(
        printed,
        [
            plain("NameWhere"),
            linked(A, "docs"),
            linked(B, B),
            plain("cend")
        ]
    );
}

#[test]
fn every_row_of_a_wrapped_link_has_the_full_target() {
    let label = "a label that is too long for one row";
    let url = long_url();
    for (text, target, shown) in [
        (format!("[{label}]({A})"), A, label),
        (format!("- [{label}]({A})"), A, label),
        (format!("> [{label}]({A})"), A, label),
        (url.clone(), &url, &url),
        (format!("- {url}"), &url, &url),
        (format!("- > <{url}>"), &url, &url),
    ] {
        let entry = render_markdown(&text, Style::default(), 14, None);
        assert!(entry.total_height > 2, "{text}");
        let mut screen = Screen::new(14, entry.total_height, true);
        let printed = screen.draw(|frame| frame.render_widget(entry, frame.area()));
        let links = printed.iter().filter(|part| part.target.is_some());
        let links: Vec<_> = links.collect();
        assert!(links
            .iter()
            .all(|part| part.target.as_deref() == Some(target)));
        // The space where a row ends isn't drawn.
        let drawn: String = links
            .iter()
            .map(|part| part.text.replace(' ', ""))
            .collect();
        assert_eq!(drawn, shown.replace(' ', ""), "{text}");
    }
}

#[test]
fn a_url_split_by_emphasis_links_to_its_written_form() {
    let written = "https://x.test/pkg/__init__.py";
    let shown = "https://x.test/pkg/init.py";
    for width in [16, 80] {
        for (text, after) in [
            (written.to_string(), None),
            (format!("- item {written}"), None),
            (format!("{written},**Next**"), Some(",Next")),
            (format!("- item {written},**Next**"), Some(",Next")),
            (format!("{written} then"), Some("then")),
        ] {
            let mut expected = vec![linked(written, shown)];
            expected.extend(after.map(plain));
            let mut printed = markdown(&text, width);
            if text.starts_with('-') {
                assert_eq!(printed.remove(0), plain("-item"));
            }
            assert_eq!(printed, expected, "{text} at {width}");
        }
    }
    for (cell, after) in [
        (written.to_string(), "│"),
        (format!("{written},**Next**"), ",Next│"),
    ] {
        let printed = markdown(&format!("|a|\n|-|\n|{cell}|"), 80);
        let link = printed
            .iter()
            .position(|part| part.target.is_some())
            .unwrap();
        assert_eq!(printed[link], linked(written, shown));
        assert!(printed[link + 1].text.starts_with(after), "{printed:?}");
        assert_eq!(printed.len(), link + 2, "{printed:?}");
    }
}

#[test]
fn a_url_in_a_table_cell_does_not_link_the_next_cell() {
    for (row, target) in [
        ("|https://x.test/a|bee|", "https://x.test/a"),
        ("|https://x.test/__a__|bee|", "https://x.test/__a__"),
    ] {
        let printed = markdown(&format!("|1|2|\n|-|-|\n{row}"), 60);
        let links: Vec<_> = printed
            .iter()
            .filter(|part| part.target.is_some())
            .collect();
        assert_eq!(links, [&linked(target, "https://x.test/a")]);
        assert!(printed.last().unwrap().text.contains("bee"), "{printed:?}");
    }
}

#[test]
fn other_targets_print_as_plain_text() {
    let long = format!("https://a.test/{}", "x".repeat(MAX_TARGET_BYTES));
    for url in [
        "javascript:alert(1)",
        "file:///etc/passwd",
        "cid:document",
        "mailto:me@a.test",
        "docs/guide.md",
        "/docs/guide.md",
        &long,
    ] {
        let entry = render_markdown(&format!("[docs]({url})"), Style::default(), 60, None);
        assert_eq!(printed(entry.clone(), 60), [plain("docs")], "{url}");
        let mut buffer = Buffer::empty(Rect::new(0, 0, 4, 1));
        entry.render(buffer.area, &mut buffer);
        let cell = &buffer[(0, 0)];
        assert_eq!(cell.fg, Color::Blue, "{url}");
        assert!(cell.modifier.contains(ratatui::style::Modifier::UNDERLINED));

        let row = printed(link_row("docs", url, 60), 60);
        assert_eq!(row, [plain(&format!("→docs({url})"))]);
        assert_eq!(
            printed(link_row("", url, 60), 60),
            [plain(&format!("→{url}"))]
        );
    }
}

#[test]
fn link_rows_link_the_label_and_the_url_but_not_the_arrow() {
    let url = long_url();
    for width in [1, 2, 5, 9, 16, 40, 200] {
        assert_eq!(
            printed(link_row("two words", &url, width), width),
            [
                plain(if width > 2 { "→" } else { "" }),
                linked(&url, "two words"),
                plain("("),
                linked(&url, &url),
                plain(")"),
            ]
            .into_iter()
            .filter(|part| !part.text.is_empty())
            .collect::<Vec<_>>(),
            "width {width}"
        );
        for text in ["", &url] {
            let row = printed(link_row(text, &url, width), width);
            assert_eq!(row.last(), Some(&linked(&url, &url)), "width {width}");
            assert_eq!(row.len(), usize::from(width > 2) + 1, "width {width}");
        }
    }
}

/// `entries` as the scrolled transcript draws them: one that is cut off at the
/// edge of the screen is copied from a buffer of its own.
fn scrolled(entries: &[RenderedEntry], position: usize, width: u16, height: u16) -> Vec<Printed> {
    let mut scroll = ScrollState::new();
    scroll.follow = false;
    scroll.position = position;
    Screen::new(width, height, true).draw(|frame| {
        let heights = entries.iter().map(|entry| entry.total_height.into());
        let heights = heights.collect();
        scroll.lay_out(frame.area(), heights, None, false);
        scroll.render(frame, frame.area(), entries, |entry| {
            (usize::from(entry.total_height), entry.clone())
        });
    })
}

#[test]
fn a_link_cut_off_at_the_edge_of_the_screen_keeps_its_full_target() {
    let url = long_url();
    for entry in [
        render_markdown(&format!("[docs]({A})\n\n{url}"), Style::default(), 10, None),
        link_row("docs", &url, 10),
    ] {
        let whole = entry.total_height;
        // Rows 3 and up of either entry hold nothing but the URL.
        for position in 3..usize::from(whole - 3) {
            let start = scrolled(std::slice::from_ref(&entry), position, 10, 2);
            let [Printed { target, text }] = start.as_slice() else {
                panic!("{start:?}");
            };
            assert_eq!(target.as_deref(), Some(url.as_str()));
            assert_eq!(text.len(), 20);
            assert!(url.contains(text.as_str()), "{text}");
        }
    }
    let first = scrolled(&[link_row("docs", &url, 10)], 0, 10, 2);
    assert_eq!(
        join(first),
        [
            plain("→"),
            linked(&url, "docs"),
            plain("("),
            linked(&url, &url[..10])
        ]
    );
}

#[test]
fn a_link_cut_off_at_the_top_above_another_keeps_its_full_target() {
    let url = long_url();
    let text = format!("[docs]({A})\n\n{url}");
    for (first, url_row, between) in [
        (render_markdown(&text, Style::default(), 10, None), 2, "→"),
        (link_row("docs", &url, 10), 1, ")→"),
    ] {
        let entries = [first, link_row("next", B, 10)];
        let [cut, whole] = entries.each_ref().map(|entry| entry.total_height);
        for position in url_row..cut {
            let height = cut - position + whole;
            let shown = usize::from(position - url_row) * 10;
            assert_eq!(
                join(scrolled(&entries, position.into(), 10, height)),
                [
                    linked(&url, &url[shown..]),
                    plain(between),
                    linked(B, "next"),
                    plain("("),
                    linked(B, B),
                    plain(")"),
                ],
                "position {position}"
            );
        }
    }
}
