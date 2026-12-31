// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

/// The place after a message that got its text in these pieces.
fn place(pieces: &[&str]) -> Place {
    let mut place = Place::default();
    for piece in pieces {
        place.advance(piece);
    }
    place
}

fn next(pieces: &[&str], text: &str) -> Option<(usize, String)> {
    let next = place(pieces).next_message(text)?;
    Some((next.skip, next.opening))
}

#[test]
fn an_open_code_block_is_closed_and_opened_again() {
    for (sent, closing, opening) in [
        ("```rust\nlet a;\n", "```", "```rust\n"),
        ("```rust\nlet a;", "\n```", "```rust\n"),
        ("```\nplain\n", "```", "```\n"),
        ("- item\n    ```sh title=x\n    ls\n", "```", "```sh\n"),
        ("~~~~md\n```\n~~~\n", "~~~~", "~~~~md\n"),
        ("```\na\n```\n\n```py\nb\n", "```", "```py\n"),
    ] {
        assert_eq!(place(&[sent]).closing(), closing, "{sent}");
        assert_eq!(next(&[sent], "more"), Some((0, opening.into())), "{sent}");
    }
}

#[test]
fn text_outside_code_goes_on_as_it_is() {
    for sent in [
        "words",
        "words\n",
        "```\ncode\n```\n",
        "```\ncode\n````  \n",
        "```inline```\n",
        "``two``\n",
        "a ```\n",
    ] {
        assert_eq!(place(&[sent]).closing(), "", "{sent}");
        assert_eq!(next(&[sent], "more"), Some((0, String::new())), "{sent}");
    }
    // Without a line end this may still become something else.
    assert_eq!(place(&["```\ncode\n```"]).closing(), "");
}

#[test]
fn fences_are_seen_however_the_text_arrives() {
    let text = "a\n```rust\nlet a;\n```\nb\n```sh\nls";
    for cut in 0..=text.len() {
        let (first, second) = text.split_at(cut);
        assert_eq!(place(&[first, second]), place(&[text]), "{first}");
    }
}

#[test]
fn a_new_message_does_not_start_with_blank_lines() {
    assert_eq!(next(&["a"], "\n \n  - b"), Some((3, String::new())));
    assert_eq!(next(&["a\n"], " \n\n"), None);
    assert_eq!(next(&["a\n"], ""), None);
}

#[test]
fn blank_lines_in_code_are_kept() {
    assert_eq!(
        next(&["```\na\n"], "\nb"),
        Some((0, "```\n".into())),
        "the first is part of the code"
    );
    assert_eq!(
        next(&["```\na"], "\n\nb"),
        Some((1, "```\n".into())),
        "the first ends a line that the last message has"
    );
}

/// Opening the block again only to close it would show an empty one.
#[test]
fn a_block_that_only_has_to_be_closed_is_not_opened_again() {
    assert_eq!(next(&["```\na\n"], "```\n\nb"), Some((5, String::new())));
    assert_eq!(next(&["```\na\n``"], "`\nb"), Some((2, String::new())));
    assert_eq!(next(&["```\na\n```"], "\nb"), Some((1, String::new())));
    assert_eq!(next(&["```\na\n"], "```\n"), None);
    assert_eq!(next(&["```\na"], "\n```\nb"), Some((5, String::new())));
    assert_eq!(next(&["```\na\n"], "\n\n```\nb"), Some((6, String::new())));
    assert_eq!(next(&["```\na"], "```\nb"), Some((0, "```\n".into())));
}

#[test]
fn an_unfinished_fence_is_repeated_in_full() {
    assert_eq!(next(&["a\n``"], "`rust\nb"), Some((0, "``".into())));
    assert_eq!(next(&["a\n```ru"], "st\nb"), Some((0, "```ru".into())));
    assert_eq!(next(&["a\n```"], "\nb"), Some((0, "```".into())));
    // Too little to know what it becomes.
    assert_eq!(next(&["a\n`"], "`"), Some((0, "`".into())));
    assert_eq!(next(&["````\na\n``"], "`"), Some((0, "````\n``".into())));
    assert_eq!(next(&["a\n`"], "code`"), Some((0, "`".into())));
    assert_eq!(next(&["a\n`"], "\nb"), Some((1, String::new())));
}

/// Nobody has seen these, when they were left over from the last message.
#[test]
fn the_start_of_a_line_is_repeated_when_it_shows_nothing() {
    assert_eq!(next(&["a\n  "], "- b"), Some((0, "  ".into())));
    assert_eq!(next(&["a\n  "], "\n- b"), Some((1, String::new())));
    assert_eq!(next(&["```\na\n  "], "b"), Some((0, "```\n  ".into())));
    assert_eq!(next(&["```\na\n```"], "b"), Some((0, "```\n```".into())));
}

#[test]
fn a_very_long_line_is_not_a_fence() {
    let info = format!("```{}\n", "x".repeat(LONGEST_FENCE_LINE));
    let signs = "`".repeat(LONGEST_FENCE_LINE + 1);
    assert_eq!(place(&[&info]).closing(), "");
    assert_eq!(place(&[&signs]).closing(), "");
    assert_eq!(next(&[&signs], "`"), Some((0, String::new())));
    assert_eq!(next(&["```\n", &signs], "`"), Some((0, "```\n".into())));
    let spaces = " ".repeat(LONGEST_FENCE_LINE + 1);
    assert_eq!(next(&[&spaces], "a"), Some((0, String::new())));
}

/// The place is saved with every flush.
#[test]
fn only_the_end_of_a_long_line_is_kept() {
    for line in [
        "word ".repeat(2_000),
        "`".repeat(10_000),
        "\u{301}".repeat(10_000),
    ] {
        let whole = place(&[&line]);
        assert!(whole.line.len() < 20, "{}", whole.line);
        let (first, second) = line.split_at(line.len() / 4 * 2);
        assert_eq!(place(&[first, second]), whole);
        assert_eq!(whole.closing(), "");
    }
    // This is still known to be text, and the grapheme to be unfinished.
    assert_eq!(place(&["use `a`", "``\nb\n"]).closing(), "");
    assert!(place(&["words 👩\u{200d}"]).line.ends_with("👩\u{200d}"));
}

#[test]
fn debug_output_has_no_text() {
    let shown = format!("{:?}", place(&["```secret\nsecret\n``"]));
    assert!(
        !shown.contains("secret") && !shown.contains("``"),
        "{shown}"
    );
}
