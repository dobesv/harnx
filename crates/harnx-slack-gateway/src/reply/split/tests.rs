// SPDX-License-Identifier: MIT OR Apache-2.0

#[path = "../../../tests/it/markdown.rs"]
mod markdown;

use super::*;
use crate::reply::place::Continuation;
use markdown::{shown, Random, FAMILY};
use unicode_segmentation::UnicodeSegmentation;

/// Large enough for the longest fence and grapheme below, small enough for many messages.
const LIMIT: usize = 60;

fn first_part(text: &str, room: usize) -> &str {
    &text[..for_new_message(text, 0, room)]
}

fn rest_for_open_message(sent: &str, text: &str, room: usize) -> String {
    let mut place = Place::default();
    place.advance(sent);
    text[for_open_message(&place, text, room)..].to_owned()
}

#[test]
fn takes_everything_that_fits() {
    assert_eq!(first_part("ab\n\ncd", 6), "ab\n\ncd");
    assert_eq!(first_part("ééé", 3), "ééé", "counts characters, not bytes");
}

#[test]
fn cuts_at_a_paragraph_else_a_line_else_a_space_else_a_character() {
    assert_eq!(first_part("a b\n\nc\nd e f", 9), "a b\n\n");
    assert_eq!(first_part("a b\nc\nd e f", 9), "a b\nc\n");
    assert_eq!(first_part("abc de fgh", 8), "abc de ");
    assert_eq!(first_part("abcdefgh", 5), "abcde");
}

#[test]
fn a_cut_before_the_text_needs_no_other() {
    assert_eq!(rest_for_open_message("a\n", "bcd efg", 5), "bcd efg");
    assert_eq!(rest_for_open_message("a ", "bcdefgh", 5), "bcdefgh");
    assert_eq!(rest_for_open_message("a", "b cdefgh", 5), "cdefgh");
}

#[test]
fn leaves_room_to_close_a_code_block() {
    let text = "```\nab\ncd\nef\n";
    // Both lines fit, but not with the fence after them.
    assert_eq!(first_part(text, 12), "```\nab\n");
    assert_eq!(first_part(text, 14), "```\nab\ncd\n");
}

#[test]
fn cuts_before_a_code_block_and_not_after_its_first_line() {
    let text = "ab\n```\nlong line of code";
    assert_eq!(first_part(text, 18), "ab\n");
    let text = "```\nlonglineofcode";
    assert_eq!(first_part(text, 12), "```\nlong");
}

#[test]
fn a_fence_is_never_cut() {
    assert_eq!(
        rest_for_open_message("a\n", "``` rust x\nb", 6),
        "``` rust x\nb"
    );
    assert_eq!(
        rest_for_open_message("a\n```", " rust x\nb", 6),
        " rust x\nb"
    );
}

#[test]
fn a_grapheme_is_never_cut() {
    let text = format!("abc{FAMILY}");
    assert_eq!(first_part(&text, 5), "abc");
    // The open message has its first character already.
    let (sent, rest) = FAMILY.split_at("👩".len());
    let text = format!("{rest}b");
    assert_eq!(rest_for_open_message(sent, &text, 0), "b");
    let mut place = Place::default();
    place.advance(sent);
    assert_eq!(for_finished_message(&place, &text), rest.len());
    assert_eq!(for_finished_message(&place, "b"), 0);
}

#[test]
fn endless_combining_characters_are_cut_somewhere() {
    let text = format!("a{}", "\u{301}".repeat(3_000));
    let part = first_part(&text, 1_000);
    assert_eq!(part.chars().count(), 1_000);
}

/// Whether leaving this out changes nothing: blank lines and at most one fence.
fn is_redundant(skipped: &str) -> bool {
    let mut lines = skipped.lines().filter(|line| !line.trim().is_empty());
    let fence = lines.next().unwrap_or_default().trim();
    fence.trim_start_matches(['`', '~']).is_empty() && lines.next().is_none()
}

#[test]
fn the_parts_of_a_text_are_the_text() {
    for seed in 1..=5_000 {
        let text = Random::new(seed).text();
        let boundaries: Vec<_> = text
            .grapheme_indices(true)
            .map(|(index, _)| index)
            .collect();
        let mut place = Place::default();
        let (mut rest, mut messages) = (text.as_str(), Vec::new());
        let mut joined = String::new();
        while let Some(Continuation { skip, opening }) = place.next_message(rest) {
            assert!(is_redundant(&rest[..skip]), "seed {seed}: {text}");
            let message = format!("{opening}{}", &rest[skip..]);
            let end = for_new_message(&message, opening.len(), LIMIT);
            assert!(end > opening.len(), "seed {seed} stands still: {text}");
            place = Place::default();
            place.advance(&message[..end]);
            joined += &rest[..skip];
            joined += &message[opening.len()..end];
            rest = &rest[skip + end - opening.len()..];
            let start = text.len() - rest.len();
            assert!(
                rest.is_empty() || boundaries.contains(&start),
                "seed {seed} cuts a grapheme: {text}"
            );
            messages.push(format!("{}{}", &message[..end], place.closing()));
        }
        joined += rest;
        assert_eq!(joined, text, "seed {seed}");
        for message in &messages {
            assert!(message.chars().count() <= LIMIT, "seed {seed}: {message}");
            assert!(!message.starts_with('\n'), "seed {seed}: {message}");
        }
        assert_eq!(
            shown(&messages),
            shown(std::slice::from_ref(&text)),
            "seed {seed}: {text}"
        );
    }
}

/// The same when the text comes in pieces and messages end early, as they do by age.
#[test]
fn text_that_comes_in_pieces_stays_the_same() {
    for seed in 1..=5_000 {
        let mut random = Random::new(seed);
        let text = random.text();
        let mut messages: Vec<(String, Place)> = Vec::new();
        let (mut buffer, mut waiting) = (String::new(), text.as_str());
        while !waiting.is_empty() {
            let piece: String = waiting.chars().take(1 + random.below(30)).collect();
            waiting = &waiting[piece.len()..];
            buffer += &piece;
            let is_old = random.below(6) == 0;
            send(&mut messages, &mut buffer, is_old);
        }
        assert!(
            buffer.trim_matches(['`', '~', '\n', ' ']).is_empty(),
            "seed {seed}"
        );
        let messages: Vec<_> = messages
            .into_iter()
            .map(|(message, place)| message + &place.closing())
            .collect();
        for message in &messages {
            // A grapheme or a fence that came in pieces may go over.
            assert!(
                message.chars().count() <= LIMIT + 10,
                "seed {seed}: {message}"
            );
        }
        assert_eq!(
            shown(&messages),
            shown(std::slice::from_ref(&text)),
            "seed {seed}: {text}"
        );
    }
}

fn send(messages: &mut Vec<(String, Place)>, buffer: &mut String, is_old: bool) {
    let mut last = Place::default();
    if let Some((message, place)) = messages.last_mut() {
        let room = LIMIT.saturating_sub(message.chars().count());
        let length = if is_old {
            for_finished_message(place, buffer)
        } else {
            for_open_message(place, buffer, room)
        };
        let head: String = buffer.drain(..length).collect();
        place.advance(&head);
        *message += &head;
        last = place.clone();
    }
    while let Some(Continuation { skip, opening }) = last.next_message(buffer) {
        let message = format!("{opening}{}", &buffer[skip..]);
        let end = for_new_message(&message, opening.len(), LIMIT);
        buffer.drain(..skip + end - opening.len());
        last = Place::default();
        last.advance(&message[..end]);
        messages.push((message[..end].to_owned(), last.clone()));
    }
}
