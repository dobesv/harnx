//! Body view edge cases: legacy id-less results, regex work limits, a match
//! window narrowed to fit, byte pages, and a complete page that fits exactly.

use super::*;

/// NEEDLE with `before` and `after` quotes around it.
fn quoted_needle(before: usize, after: usize) -> String {
    format!("{}NEEDLE{}", "\"".repeat(before), "\"".repeat(after))
}

#[test]
fn a_pattern_that_backtracks_without_bound_fails_on_its_line() {
    // The lookahead puts the loop on the backtracking engine, which tries
    // 2^30 ways to split 30 a's before failing to find a `c`; the per-line
    // backtrack limit stops it.
    let body = format!("ok\n{}", "a".repeat(30));
    let error = PLAIN
        .call(
            &session(&body),
            json!({"call_id": "c1", "view": "body", "grep": "(?:a|(?=a)a)*c"}),
        )
        .unwrap_err();
    assert!(error.starts_with("grep failed on body line 2: "), "{error}");
    assert!(error.to_lowercase().contains("backtrack"), "{error}");
}

#[test]
fn the_backtrack_limit_is_lower_than_the_regex_default() {
    // 15 a's take more than 100,000 backtracking steps but fewer than
    // fancy_regex's default 1,000,000, so only the lowered limit fails.
    let pattern = "(?:a|(?=a)a)*c";
    let line = "a".repeat(15);
    let default = fancy_regex::Regex::new(pattern).unwrap();
    assert_eq!(default.is_match(&line).ok(), Some(false));
    let error = PLAIN
        .call(
            &session(&format!("ok\n{line}")),
            json!({"call_id": "c1", "view": "body", "grep": pattern}),
        )
        .unwrap_err();
    assert!(error.starts_with("grep failed on body line 2: "), "{error}");
}

#[test]
fn a_pattern_compiling_past_the_size_limit_is_rejected() {
    // Fifty Unicode word characters compile to more than the 2 MiB grep
    // allows, though within the regex crate's 10 MiB default.
    let pattern = r"\w{50}";
    assert!(fancy_regex::Regex::new(pattern).is_ok());
    let error = PLAIN
        .call(
            &session("word"),
            json!({"call_id": "c1", "view": "body", "grep": pattern}),
        )
        .unwrap_err();
    assert!(error.starts_with("invalid grep regex: "), "{error}");
    // A modest repetition still compiles.
    PLAIN
        .call(
            &session("word"),
            json!({"call_id": "c1", "view": "body", "grep": r"\w{4}"}),
        )
        .unwrap();
}

#[test]
fn a_match_too_wide_for_the_budget_is_narrowed_to_fit() {
    // Quotes double when the text block escapes them (and again in the
    // script copy), so the default 500-character window can't fit 1 KiB.
    let line = quoted_needle(1_000, 1_000);
    let entries = session(&format!("before\n{line}\nafter"));
    for run in [PLAIN, SCRIPT] {
        let response = run
            .call(
                &entries,
                json!({"call_id": "c1", "view": "body", "grep": "NEEDLE", "max_output_bytes": 1_024}),
            )
            .unwrap();
        let shown = rows(&response);
        assert!(shown.starts_with("2: [..."), "{shown}");
        assert!(shown.contains("NEEDLE"), "{shown}");
        let quotes = shown.matches('"').count();
        assert!(quotes > 0 && quotes < 494, "window of {quotes} quotes");
        if run.structured {
            let page = &response["structuredContent"];
            assert_eq!(page["matches"], 1);
            assert_eq!(page["rows"][0]["n"], 2);
            assert_eq!(page["rows"][0]["kind"], "match");
        }
    }
}

/// Raise the budget one byte at a time over a match with `before` and `after`
/// quotes around it, whose row is `marker_free` on one side from `width`
/// characters on. That row is smaller than slightly narrower ones, so it must
/// be used as soon as it fits; and a larger budget never shows less.
fn assert_marker_free_width_is_used(
    (before, after): (usize, usize),
    marker_free: fn(&str) -> bool,
    width: usize,
) {
    let entries = session(&quoted_needle(before, after));
    for run in [PLAIN, SCRIPT] {
        let mut quotes_before = 0;
        let mut check = |budget: usize| {
            let response = run
                .call(
                    &entries,
                    json!({"call_id": "c1", "view": "body", "grep": "NEEDLE", "max_output_bytes": budget}),
                )
                .unwrap();
            let shown = rows(&response);
            let quotes = shown.matches('"').count();
            assert!(
                quotes >= quotes_before,
                "budget {budget} shows {quotes} quotes, a smaller one showed {quotes_before}"
            );
            quotes_before = quotes;
            (shown, output_len(&response))
        };
        assert!(!marker_free(&check(1_024).0));
        let (budget, (shown, size)) = (1_025..8_192)
            .map(|budget| (budget, check(budget)))
            .find(|(_, (shown, _))| marker_free(shown))
            .expect("a row that reaches the end of the line");
        assert_eq!(size, budget, "{shown}");
        assert_eq!(shown.matches('"').count(), width - "NEEDLE".len());
        for budget in budget + 1..budget + 64 {
            assert!(marker_free(&check(budget).0), "budget {budget}");
        }
    }
}

#[test]
fn a_narrowed_match_takes_the_width_that_reaches_the_lines_start() {
    // A quarter of the window leads up to the match: 110 of 440.
    let marker_free = |shown: &str| !shown.starts_with("1: [...");
    assert_marker_free_width_is_used((110, 1_000), marker_free, 440);
}

#[test]
fn a_narrowed_match_takes_the_width_that_reaches_the_lines_end() {
    // 109 characters lead up to the match, and 330 are left from it on.
    let marker_free = |shown: &str| !shown.ends_with(" chars]");
    assert_marker_free_width_is_used((1_000, 324), marker_free, 439);
}

#[test]
fn a_byte_page_names_its_line_end_and_whether_the_budget_cut_it() {
    let entries = session("a\nbb\nccc\ndddd");
    let page = SCRIPT
        .call(
            &entries,
            json!({"call_id": "c1", "view": "body", "byte_offset": 5, "byte_limit": 6}),
        )
        .unwrap();
    let fields = &page["structuredContent"];
    assert_eq!(fields["text"], "ccc\ndd");
    assert_eq!(fields["byte_offset"], 5);
    assert_eq!(fields["byte_end"], 11);
    assert_eq!(fields["start_line"], 3);
    // Stopping at byte_limit is a full page, not a cut one.
    assert_eq!(fields["truncated"], false);
    assert_eq!(next(&page).unwrap()["byte_offset"], 11);

    // The budget, not byte_limit, ends this page.
    let entries = session(&format!("a\n{}", "x".repeat(5_000)));
    let page = SCRIPT
        .call(
            &entries,
            json!({"call_id": "c1", "view": "body", "byte_offset": 2, "max_output_bytes": 1_024}),
        )
        .unwrap();
    let fields = &page["structuredContent"];
    let end = fields["byte_end"].as_u64().unwrap();
    assert!(end > 2 && end < 5_002, "{end}");
    assert_eq!(fields["start_line"], 2);
    assert_eq!(fields["truncated"], true);
    assert_eq!(next(&page).unwrap()["byte_offset"], end);
    assert!(text(&page).ends_with(&format!(
        "[cut at max_output_bytes: continue with {}]",
        next(&page).unwrap()
    )));
}

#[test]
fn a_legacy_result_without_an_id_is_paired_with_its_call_by_position() {
    // Calls at 2; results at 3, where c2's carries its id and the other two
    // were written without one. Replay gives c1 the first id-less result
    // and c3 the second.
    let mut legacy = result_entry(&[
        ("", "bash", text_output("first")),
        ("c2", "bash", text_output("second")),
        ("", "bash", text_output("third\nlines\nhere")),
    ]);
    let SessionLogEntry::ToolResults { results, .. } = &mut legacy else {
        unreachable!()
    };
    results[0].id = None;
    results[2].id = None;
    let entries = vec![
        message(MessageRole::User, "go"),
        tool_calls(&[("c1", "bash"), ("c2", "bash"), ("c3", "bash")]),
        legacy,
    ];
    let response = plain(&entries, json!({"call_id": "c1", "view": "body"})).unwrap();
    assert_eq!(rows(&response), "1: first");
    let response = plain(&entries, json!({"call_id": "c2", "view": "body"})).unwrap();
    assert_eq!(rows(&response), "1: second");
    let first = plain(
        &entries,
        json!({"call_id": "c3", "view": "body", "limit": 1}),
    )
    .unwrap();
    assert_eq!(rows(&first), "1: third");
    // The continuation's window keeps the call, so the pairing holds.
    let follow = next(&first).expect("more lines");
    assert_eq!(follow["index_min"], 2);
    assert_eq!(follow["index_max"], 3);
    let second = plain(&entries, follow).unwrap();
    assert_eq!(rows(&second), "2: lines");
    // Without the call in the window there is nothing to pair with.
    let error = plain(
        &entries,
        json!({"call_id": "c3", "view": "body", "index_min": 3}),
    )
    .unwrap_err();
    assert!(error.contains("no tool result with call_id"), "{error}");
}

#[test]
fn a_page_that_completes_the_read_is_taken_when_it_fits_exactly() {
    // The complete page ends with `[end of body]`; the page one line, byte or
    // match short of it carries a continuation and is larger. A budget of
    // exactly the complete page's size must return it, not a cut page.
    let mut body = (1..=60)
        .map(|n| format!("hit line {n:02} with some padding"))
        .collect::<Vec<_>>()
        .join("\n");
    body.push_str("\nhit");
    let entries = session(&body);
    for run in [PLAIN, SCRIPT] {
        for extra in [json!({}), json!({"byte_offset": 0}), json!({"grep": "hit"})] {
            let mut arguments = json!({"call_id": "c1", "view": "body"});
            arguments
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            let whole = run.call(&entries, arguments.clone()).unwrap();
            assert_eq!(next(&whole), None, "{extra}");
            let size = output_len(&whole);
            assert!(size >= 1_024, "{size}");
            arguments["max_output_bytes"] = json!(size);
            let exact = run.call(&entries, arguments.clone()).unwrap();
            assert_eq!(next(&exact), None, "{extra} at {size}");
            assert_eq!(text(&exact), text(&whole), "{extra}");
            // One byte less: a cut page that continues.
            arguments["max_output_bytes"] = json!(size - 1);
            let cut = run.call(&entries, arguments).unwrap();
            assert!(next(&cut).is_some(), "{extra} at {}", size - 1);
        }
    }
}

#[test]
fn byte_paging_by_one_byte_still_emits_whole_characters() {
    let body = "é漢😀ab";
    let entries = session(body);
    let mut arguments = json!({"call_id": "c1", "view": "body", "byte_offset": 0, "byte_limit": 1});
    let mut pieces = Vec::new();
    loop {
        let response = SCRIPT.call(&entries, arguments).unwrap();
        pieces.push(
            response["structuredContent"]["text"]
                .as_str()
                .unwrap()
                .to_string(),
        );
        match next(&response) {
            Some(following) => {
                assert_eq!(following["byte_limit"], 1);
                arguments = following;
            }
            None => break,
        }
    }
    assert_eq!(pieces, ["é", "漢", "😀", "a", "b"]);
    // A limit inside a later character rounds down to the one before it.
    let response = SCRIPT
        .call(
            &entries,
            json!({"call_id": "c1", "view": "body", "byte_offset": 0, "byte_limit": 4}),
        )
        .unwrap();
    assert_eq!(response["structuredContent"]["text"], "é");
    assert_eq!(next(&response).unwrap()["byte_offset"], 2);
    let schema = crate::session_history::body::properties();
    let description = schema["byte_limit"]["description"].as_str().unwrap();
    assert!(
        description.contains("whole UTF-8 character"),
        "{description}"
    );
}

#[test]
fn trailing_context_is_cut_before_the_last_block_is_dropped() {
    // Two blocks; the second ends with a long context line. Every match and
    // all but that context fit, so the page completes with its context cut
    // rather than stopping after the first block with a continuation.
    let pad = "p".repeat(300);
    let tail = "t".repeat(490);
    let body = format!(
        "hit one {pad}\nnear\nfar\nfar\nfar\nhit two {pad}\nnear\nfar\nfar\nfar\nhit three {pad}\n{tail}"
    );
    let entries = session(&body);
    for run in [PLAIN, SCRIPT] {
        let mut arguments = json!({"call_id": "c1", "view": "body", "grep": "hit", "context": 1});
        let whole = run.call(&entries, arguments.clone()).unwrap();
        assert_eq!(next(&whole), None);
        assert!(text(&whole).contains(&tail));
        let budget = output_len(&whole) - 300;
        assert!(budget >= 1_024, "{budget}");
        arguments["max_output_bytes"] = json!(budget);
        let cut = run.call(&entries, arguments).unwrap();
        assert_eq!(next(&cut), None, "{}", text(&cut));
        let shown = rows(&cut);
        assert!(
            shown.contains("1: hit one") && shown.contains("11: hit three"),
            "{shown}"
        );
        assert!(!shown.contains(&tail), "{shown}");
        assert!(
            text(&cut).ends_with("; context truncated]"),
            "{}",
            text(&cut)
        );
        if run.structured {
            assert_eq!(cut["structuredContent"]["context_truncated"], true);
        }
    }
}

#[test]
fn a_page_that_completes_a_matchs_context_is_found_below_a_larger_failing_one() {
    // One merged block: match, blank, match, blank, match. The page that
    // completes the first match's context (two rows) is smaller than the
    // one-row page, which carries "; context truncated". The smallest budget
    // that fits a full-width page must therefore get the two-row page, not
    // fall back to a narrowed match.
    let hit = format!("M{}", "\"".repeat(499));
    let body = format!("{hit}\n\n{hit}\n\n{hit}");
    let entries = session(&body);
    let arguments = |budget: usize| json!({"call_id": "c1", "view": "body", "grep": "M", "context": 1, "max_output_bytes": budget});
    let (budget, first_full) = (1_024..8_192)
        .map(|budget| (budget, PLAIN.call(&entries, arguments(budget)).unwrap()))
        .find(|(_, response)| !rows(response).contains(" [..."))
        .expect("a full-width page");
    // Taken as soon as it fits, not only once a larger page would fit too.
    assert_eq!(budget, output_len(&first_full));
    assert_eq!(
        rows(&first_full),
        format!("1: {hit}\n2- "),
        "{}",
        text(&first_full)
    );
    assert!(!text(&first_full).contains("context truncated"));
    assert!(next(&first_full).is_some());
}

#[test]
fn leading_context_is_dropped_to_keep_the_match_and_what_follows() {
    let wide = "w".repeat(450);
    let body = format!("{wide}\n{wide}\nNEEDLE\nafter one\nafter two\nfar\nfar\nfar");
    let entries = session(&body);
    for run in [PLAIN, SCRIPT] {
        let response = run
            .call(
                &entries,
                json!({"call_id": "c1", "view": "body", "grep": "NEEDLE", "context": 2, "max_output_bytes": 1_024}),
            )
            .unwrap();
        assert_eq!(
            rows(&response),
            "3: NEEDLE\n4- after one\n5- after two",
            "{}",
            text(&response)
        );
        assert_eq!(next(&response), None);
        // The dropped leading context is reported like cut trailing context.
        assert!(
            text(&response).ends_with("; context truncated]"),
            "{}",
            text(&response)
        );
        if run.structured {
            assert_eq!(response["structuredContent"]["context_truncated"], true);
        }
        // With room for all of it, the context is complete and not flagged.
        let whole = run
            .call(
                &entries,
                json!({"call_id": "c1", "view": "body", "grep": "NEEDLE", "context": 2}),
            )
            .unwrap();
        assert!(rows(&whole).starts_with("1- "), "{}", text(&whole));
        assert!(
            !text(&whole).contains("context truncated"),
            "{}",
            text(&whole)
        );
        if run.structured {
            assert_eq!(whole["structuredContent"]["context_truncated"], false);
        }
    }
}

#[test]
fn a_narrowed_match_without_its_leading_context_is_flagged() {
    // As in the narrowing test, but the line before the match is context:
    // only the narrowed match row fits, so that context is left out.
    let line = quoted_needle(1_000, 1_000);
    let entries = session(&format!("before\n{line}"));
    for run in [PLAIN, SCRIPT] {
        let response = run
            .call(
                &entries,
                json!({"call_id": "c1", "view": "body", "grep": "NEEDLE", "context": 1, "max_output_bytes": 1_024}),
            )
            .unwrap();
        let shown = rows(&response);
        assert!(shown.starts_with("2: [..."), "{shown}");
        assert!(
            text(&response).ends_with("; context truncated]"),
            "{}",
            text(&response)
        );
        if run.structured {
            assert_eq!(response["structuredContent"]["context_truncated"], true);
        }
    }
}

#[test]
fn a_larger_budget_never_shows_fewer_grep_rows() {
    // One long block of dense matches with context, so the page's size
    // drops at many counts (each match's context completing) and the fitter
    // has more steps than it probes one by one.
    let body: String = (0..80)
        .map(|n| {
            if n % 3 == 0 {
                format!("hit {n} {}\n", "h".repeat(40 + n % 7))
            } else {
                format!("ctx {n}\n")
            }
        })
        .collect();
    let entries = session(&body);
    for run in [PLAIN, SCRIPT] {
        let mut shown_before = 0;
        for budget in (1_024..6_000).step_by(23) {
            let response = run
                .call(
                    &entries,
                    json!({"call_id": "c1", "view": "body", "grep": "hit", "context": 2, "max_output_bytes": budget}),
                )
                .unwrap();
            let shown = rows(&response).lines().count();
            assert!(
                shown >= shown_before,
                "budget {budget} shows {shown} rows, a smaller one showed {shown_before}"
            );
            shown_before = shown;
        }
    }
}
