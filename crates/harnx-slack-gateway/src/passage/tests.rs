// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

const REPAIR: &str = "\n\n_(Some of that was incomplete. Here it is in full.)_\n\n";

/// Everything a thread gets when `chunks` arrive live and then the entry with `full`.
fn stream(passage: &mut Passage, chunks: &[&str], full: &str) -> String {
    let mut thread: String = chunks
        .iter()
        .filter_map(|chunk| passage.live(chunk))
        .collect();
    assert_eq!(passage.sent, thread, "what was sent is what it returned");
    thread.push_str(&passage.settle(full));
    thread
}

#[test]
fn live_text_is_sent_as_it_comes() {
    let mut passage = Passage::new();
    assert_eq!(passage.live("Hel").as_deref(), Some("Hel"));
    assert_eq!(passage.live("lo\n").as_deref(), Some("lo\n"));
    assert_eq!(passage.live(""), None);
    assert_eq!(passage.sent, "Hello\n");
}

#[test]
fn settle_returns_what_was_not_sent() {
    let mut passage = Passage::new();
    passage.live("Hello");
    assert_eq!(passage.settle("Hello world"), " world");
    assert_eq!(passage.sent, "");
}

#[test]
fn settle_returns_everything_when_no_live_text_came() {
    assert_eq!(Passage::new().settle("Hello"), "Hello");
}

#[test]
fn settle_returns_nothing_when_all_was_sent() {
    let mut passage = Passage::new();
    assert_eq!(
        stream(&mut passage, &["Hello", " world"], "Hello world"),
        "Hello world"
    );
}

#[test]
fn a_retried_call_that_streamed_it_all_again_is_not_repeated() {
    let mut passage = Passage::new();
    let thread = stream(
        &mut passage,
        &["Hello wor", "Hello", " world"],
        "Hello world",
    );
    assert_eq!(thread, "Hello worHello world");
}

#[test]
fn a_retried_call_that_was_not_seen_in_full_is_repaired() {
    let mut passage = Passage::new();
    let thread = stream(&mut passage, &["Hello wor", "Goodb"], "Goodbye");
    assert_eq!(thread, format!("Hello worGoodb{REPAIR}Goodbye"));
}

#[test]
fn a_missed_chunk_is_repaired_by_the_entry() {
    let mut passage = Passage::new();
    let thread = stream(&mut passage, &["Hello", "ld"], "Hello world");
    assert_eq!(thread, format!("Hellold{REPAIR}Hello world"));
    assert_eq!(passage.sent, "");
}

#[test]
fn a_repair_is_not_part_of_the_code_before_it() {
    let mut passage = Passage::new();
    let thread = stream(&mut passage, &["```sh\nls"], "Try `ls`.");
    assert_eq!(thread, format!("```sh\nls\n```{REPAIR}Try `ls`."));
}

#[test]
fn a_repair_goes_on_where_another_replica_stopped() {
    let mut passage = Passage::resumed(format!("Hello wor{REPAIR}Good"));
    assert_eq!(passage.settle("Goodbye"), "bye");
}

#[test]
fn an_empty_entry_ends_the_passage_and_sends_nothing() {
    let mut passage = Passage::resumed("Hel".to_owned());
    assert_eq!(passage.settle(""), "");
    assert_eq!(passage.sent, "");
    assert_eq!(passage.live("Next").as_deref(), Some("Next"));
}

#[test]
fn text_around_tool_calls_is_two_passages() {
    let mut passage = Passage::new();
    assert_eq!(
        stream(&mut passage, &["Let me", " look."], "Let me look."),
        "Let me look."
    );
    assert_eq!(stream(&mut passage, &["Found"], "Found it."), "Found it.");
}

#[test]
fn a_resumed_passage_holds_live_text_until_it_settles() {
    let mut passage = Passage::resumed("Hello".to_owned());
    // The chunks between "Hello" and this one were missed.
    assert_eq!(passage.live("ld"), None);
    assert_eq!(passage.sent, "Hello");
    assert_eq!(passage.settle("Hello world"), " world");
    assert_eq!(passage.live("Next").as_deref(), Some("Next"));
}

#[test]
fn a_passage_resumed_before_anything_was_sent_is_live() {
    let mut passage = Passage::resumed(String::new());
    assert_eq!(passage.live("Hello").as_deref(), Some("Hello"));
}

#[test]
fn settle_splits_on_characters_not_bytes() {
    let cases = [
        // A family emoji is several code points, joined.
        ("Hi \u{1F469}", "Hi \u{1F469}\u{200D}\u{1F467} there"),
        // An accent that came as a combining mark in the next chunk.
        ("cafe", "cafe\u{301} au lait"),
        ("na\u{ef}", "na\u{ef}ve"),
    ];
    for (sent, full) in cases {
        assert_eq!(stream(&mut Passage::new(), &[sent], full), full);
    }
    // These share only the first bytes of a character.
    let thread = stream(&mut Passage::new(), &["\u{1F469}"], "\u{1F467}");
    assert_eq!(thread, format!("\u{1F469}{REPAIR}\u{1F467}"));
}

/// Some providers stream reasoning as text between tags, and the entry has the tags too.
#[test]
fn thoughts_before_the_answer_are_never_sent() {
    let full = "<think>\nHmm.\n</think>\n\nHello world";
    let chunks = ["<think>\n", "Hmm", ".", "\n</think>\n\n", "Hello", " world"];
    assert_eq!(stream(&mut Passage::new(), &chunks, full), "Hello world");
    assert_eq!(
        stream(&mut Passage::new(), &["\n<thi", "nk>\nHmm."], full),
        "Hello world"
    );
    let twice = format!("<think>\nHmm.\n</think>\n{full}");
    assert_eq!(Passage::new().settle(&twice), "Hello world");
}

/// The entry starts with thoughts that the model streamed as separate events.
#[test]
fn space_between_thoughts_and_answer_does_not_cause_a_repeat() {
    let full = "<think>\nHmm.\n</think>\n\n\nHello";
    assert_eq!(stream(&mut Passage::new(), &["\n\n", "Hel"], full), "Hello");
}

#[test]
fn an_answer_that_only_looks_like_a_thought_at_first_is_sent() {
    let mut passage = Passage::new();
    assert_eq!(passage.live("<th"), None);
    assert_eq!(passage.live("is>").as_deref(), Some("<this>"));
}

#[test]
fn an_answer_about_the_tag_is_not_lost() {
    let full = "<think> is a tag";
    assert_eq!(
        stream(&mut Passage::new(), &["<think>", " is a tag"], full),
        full
    );
}

/// The connection dropped, or the model reached its output limit, while it was thinking.
#[test]
fn a_thought_that_was_cut_off_is_not_sent() {
    for full in ["<think>\nHmm, the user", "\n<thinking>\nHmm", "<think>\n"] {
        assert_eq!(stream(&mut Passage::new(), &[full], full), "", "{full:?}");
    }
    let full = "<think>\nHmm.\n</think>\n<think>\nBut";
    assert_eq!(Passage::new().settle(full), "");
}

#[test]
fn a_model_that_writes_the_longer_tag_itself_keeps_its_thoughts() {
    let full = "<thinking>Hmm.</thinking>Hello";
    assert_eq!(
        stream(
            &mut Passage::new(),
            &["<think", "ing>Hmm.", "</thinking>Hello"],
            full
        ),
        "Hello"
    );
}

#[test]
fn thoughts_during_the_answer_are_not_sent() {
    let full = "Let me look.<think>\nHmm.\n</think>\n\nFound it.";
    let chunks = [
        "Let me look.",
        "<think>\n",
        "Hmm.",
        "\n</think>\n\n",
        "Found",
        " it.",
    ];
    assert_eq!(
        stream(&mut Passage::new(), &chunks, full),
        "Let me look.\n\nFound it."
    );
}

#[test]
fn thoughts_of_a_retried_call_are_not_sent() {
    let full = "<think>\nHmm.\n</think>\n\nHello";
    let chunks = ["No no no", "<think>\n", "Hmm.", "\n</think>\n\n", "Hello"];
    assert_eq!(
        stream(&mut Passage::new(), &chunks, full),
        "No no no\n\nHello"
    );
}

/// Nothing of these answers may be lost, and none of them may be repeated because the live text
/// was read differently from the entry, wherever the chunks end.
#[test]
fn answers_that_show_the_tags_arrive_in_full() {
    let answers = [
        "Wrap it:\n```\n<think>\nHmm.\n</think>\nHello\n```\nThat's all.",
        "Start with:\n```\n<think>\n```\nand don't end it.",
        "Use <think> and </think>, or <",
    ];
    for full in answers {
        for (at, _) in full.char_indices() {
            let (first, second) = full.split_at(at);
            assert_eq!(
                stream(&mut Passage::new(), &[first, second], full),
                full,
                "at {at}"
            );
        }
        assert_eq!(
            stream(&mut Passage::new(), &single_characters(full), full),
            full
        );
    }
}

#[test]
fn thoughts_are_found_wherever_the_chunks_end() {
    let full = "<think>\nHmm.\n</think>\n\nOne.<think>\nSo.\n</think>\n\nTwo.";
    assert_eq!(
        stream(&mut Passage::new(), &single_characters(full), full),
        "One.\n\nTwo."
    );
}

/// Code that is indented is only code with all of its spaces.
#[test]
fn the_first_line_keeps_its_indentation() {
    let code = "    let a = 1;\n    let b = 2;";
    let texts = [
        code.to_owned(),
        format!("\n  \n{code}"),
        format!("<think>\nHmm.\n</think>\n\n{code}"),
        format!("\n<think>Hmm.</think>\n{code}"),
    ];
    for full in &texts {
        assert_eq!(Passage::new().settle(full), code, "{full:?}");
        let chunks = single_characters(full);
        assert_eq!(stream(&mut Passage::new(), &chunks, full), code, "{full:?}");
    }
    let full = "<think>Hmm.</think> Hello";
    assert_eq!(Passage::new().settle(full), "Hello");
    for blank in ["  ", "\n  ", "<think>\nHmm.\n</think>\n  "] {
        assert_eq!(stream(&mut Passage::new(), &[blank], blank), "");
    }
}

#[test]
fn a_thought_that_mentions_its_end_tag_is_not_sent() {
    let thought = "<think>\nThey ask about </think>, which ends it.\n</think>\n\n";
    for (full, expected) in [
        (format!("{thought}Hello"), "Hello"),
        (format!("Wait.{thought}Hello"), "Wait.\n\nHello"),
    ] {
        assert_eq!(Passage::new().settle(&full), expected);
        let chunks = single_characters(&full);
        assert_eq!(stream(&mut Passage::new(), &chunks, &full), expected);
    }
}

/// Then the tag isn't on a line of its own, and the answer must not be taken for a thought.
#[test]
fn an_answer_after_a_thought_the_model_ended_itself_is_not_lost() {
    for (full, expected) in [
        ("<think>\nHmm.</think>Hello", "Hello"),
        ("<think>\nHmm.\n</think>Hello", "Hello"),
        (
            "Use <think>\nHmm.</think> here.<think>\nSo.\n</think>\n\nDone.",
            "Use <think>\nHmm.</think> here.\n\nDone.",
        ),
    ] {
        let chunks = single_characters(full);
        assert_eq!(stream(&mut Passage::new(), &chunks, full), expected);
    }
}

fn single_characters(text: &str) -> Vec<&str> {
    text.split_inclusive(|_| true).collect()
}
