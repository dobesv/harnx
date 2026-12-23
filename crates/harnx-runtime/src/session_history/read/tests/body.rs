//! `view: "body"`: one earlier result's text, searched with grep, paged by
//! line or byte, found by `call_id` across capped scans. Every test that
//! pages follows the `next` arguments a response gives, unchanged.

use super::*;
use crate::session_history::budget::{output_len, ContextHeadroom};

/// An MCP text result.
fn text_output(text: &str) -> Value {
    json!({"content": [{"type": "text", "text": text}]})
}

fn result_entry(results: &[(&str, &str, Value)]) -> SessionLogEntry {
    SessionLogEntry::ToolResults {
        handoff_selection: None,
        results: results
            .iter()
            .map(|(id, name, output)| ToolOutput {
                id: Some(id.to_string()),
                name: name.to_string(),
                output: output.clone(),
                markdown: None,
                content: Vec::new(),
                user_surfaces: Vec::new(),
                switch_agent: None,
                coalesce_key: None,
            })
            .collect(),
        timestamp: None,
    }
}

/// A session whose one result, `c1` from `bash` at entry 3, is `body`.
fn session(body: &str) -> Vec<SessionLogEntry> {
    vec![
        message(MessageRole::User, "run it"),
        tool_calls(&[("c1", "bash")]),
        result_entry(&[("c1", "bash", text_output(body))]),
        message(MessageRole::Assistant, "done"),
    ]
}

/// The seven-line body of the plan's examples.
const SEVEN: &str = "a\nfoo1\nb\nc\nd\ne\nfoo2";

/// What the log returns for the request: entries from `index_min` to
/// `index_max`, stopping after `cap` of them the way the scan caps do.
fn scan(entries: &[SessionLogEntry], request: &HistoryRead, cap: Option<usize>) -> LoadedWindow {
    let ReadMode::Sequential(seq) = &request.resolved().mode else {
        panic!("a body read scans a window");
    };
    let (low, high) = (
        seq.index_min.unwrap_or(1),
        seq.index_max.unwrap_or(u64::MAX),
    );
    let mut chosen: Vec<(u64, SessionLogEntry)> = entries
        .iter()
        .cloned()
        .enumerate()
        .map(|(position, entry)| (position as u64 + 1, entry))
        .filter(|(index, _)| (low..=high).contains(index))
        .collect();
    let capped = cap.is_some_and(|cap| chosen.len() > cap);
    if let Some(cap) = cap {
        chosen.truncate(cap);
    }
    let scanned_through = chosen.last().map(|(index, _)| *index);
    LoadedWindow::Sequential {
        entries: chosen,
        capped,
        scanned_through,
    }
}

struct Run {
    cap: Option<usize>,
    headroom: Option<ContextHeadroom>,
    structured: bool,
}

const PLAIN: Run = Run {
    cap: None,
    headroom: None,
    structured: false,
};
const SCRIPT: Run = Run {
    cap: None,
    headroom: None,
    structured: true,
};

impl Run {
    /// The provider response for `arguments`, checked against the budget
    /// it was given.
    fn call(&self, entries: &[SessionLogEntry], arguments: Value) -> Result<Value, String> {
        let mut request = HistoryRead::parse(arguments)?;
        request.limit_to_headroom(self.headroom);
        // As the provider does, check an `open_round` against the log.
        // The replay is fed in capped pages, as `replay_round` loads it.
        let check = request.round_check().map(|mut check| {
            let (from, through) = check.span();
            let span: Vec<(u64, SessionLogEntry)> = numbered(entries)
                .filter(|(index, _)| (from..=through).contains(index))
                .collect();
            for page in span.chunks(self.cap.unwrap_or(usize::MAX).max(1)) {
                if !check.feed(page.to_vec()) {
                    break;
                }
            }
            check
        });
        request.confirm_open_round(check)?;
        let body = request.body.as_ref().expect("a body read");
        let response = body.respond(
            scan(entries, &request, self.cap),
            &request.budget,
            self.structured,
        )?;
        let size = output_len(&response);
        assert!(
            size <= request.budget.applied,
            "response is {size} bytes, budget {}",
            request.budget.applied
        );
        assert_eq!(response.get("structuredContent").is_some(), self.structured);
        Ok(response)
    }
}

/// `entries` with their one-based log indexes.
fn numbered(entries: &[SessionLogEntry]) -> impl Iterator<Item = (u64, SessionLogEntry)> + '_ {
    (1..).zip(entries.iter().cloned())
}

fn plain(entries: &[SessionLogEntry], arguments: Value) -> Result<Value, String> {
    PLAIN.call(entries, arguments)
}

fn text(response: &Value) -> &str {
    response["content"][0]["text"].as_str().expect("text block")
}

/// The page between the header and the note.
fn rows(response: &Value) -> String {
    let lines: Vec<&str> = text(response).lines().collect();
    lines[1..lines.len() - 1].join("\n")
}

/// The continuation the note gives, parsed from the plain text, and checked
/// against the structured `next` in script mode.
fn next(response: &Value) -> Option<Value> {
    let note = text(response).lines().last().expect("note");
    let from_text = note
        .find(" with {")
        .map(|at| serde_json::from_str(&note[at + 6..note.len() - 1]).expect("next JSON"));
    if let Some(structured) = response.get("structuredContent") {
        assert_eq!(structured["next"], from_text.clone().unwrap_or(Value::Null));
    }
    from_text
}

// ---- grep ----

#[test]
fn grep_separates_blocks_that_are_not_adjacent() {
    let response = plain(
        &session(SEVEN),
        json!({"call_id": "c1", "view": "body", "grep": "foo", "context": 1}),
    )
    .unwrap();
    assert_eq!(
        text(&response),
        "[call_id \"c1\" (bash), entry 3: 7 lines, 19 bytes; grep \"foo\" context 1 in lines \
         1-7: 2 matching lines, showing lines 1-7]\n\
         1- a\n2: foo1\n3- b\n--\n6- e\n7: foo2\n\
         [no more matches in lines 1-7]"
    );
    assert_eq!(next(&response), None);
}

#[test]
fn grep_merges_overlapping_and_adjacent_context() {
    let response = plain(
        &session(SEVEN),
        json!({"call_id": "c1", "view": "body", "grep": "foo1|d", "context": 1}),
    )
    .unwrap();
    assert_eq!(rows(&response), "1- a\n2: foo1\n3- b\n4- c\n5: d\n6- e");
    // Adjacent without overlap: 2..2 and 3..3 still print as one block.
    let response = plain(
        &session(SEVEN),
        json!({"call_id": "c1", "view": "body", "grep": "foo1|^b$"}),
    )
    .unwrap();
    assert_eq!(rows(&response), "2: foo1\n3: b");
}

#[test]
fn grep_in_script_mode_returns_rows_and_block_breaks() {
    let response = SCRIPT
        .call(
            &session(SEVEN),
            json!({"call_id": "c1", "view": "body", "grep": "foo", "context": 1}),
        )
        .unwrap();
    let structured = &response["structuredContent"];
    assert_eq!(structured["status"], "found");
    assert_eq!(structured["call_id"], "c1");
    assert_eq!(structured["tool"], "bash");
    assert_eq!(structured["entry_index"], 3);
    assert_eq!(structured["total_lines"], 7);
    assert_eq!(structured["total_bytes"], 19);
    assert_eq!(structured["mode"], "grep");
    assert_eq!(structured["matches"], 2);
    assert_eq!(structured["breaks_before"], json!([6]));
    assert_eq!(structured["truncated"], false);
    assert_eq!(structured["next"], Value::Null);
    assert_eq!(
        structured["rows"],
        json!([
            {"n": 1, "kind": "context", "text": "a"},
            {"n": 2, "kind": "match", "text": "foo1"},
            {"n": 3, "kind": "context", "text": "b"},
            {"n": 6, "kind": "context", "text": "e"},
            {"n": 7, "kind": "match", "text": "foo2"},
        ])
    );
}

#[test]
fn a_found_body_without_matches_differs_from_a_scan_that_has_not_reached_it() {
    let response = SCRIPT
        .call(
            &session(SEVEN),
            json!({"call_id": "c1", "view": "body", "grep": "nothing"}),
        )
        .unwrap();
    let structured = &response["structuredContent"];
    assert_eq!(structured["status"], "found");
    assert_eq!(structured["rows"], json!([]));
    assert_eq!(structured["next"], Value::Null);
    assert!(text(&response).ends_with("[no matches in lines 1-7]"));
}

#[test]
fn grep_offset_and_limit_bound_the_lines_searched_but_not_the_context() {
    let response = plain(
        &session(SEVEN),
        json!({"call_id": "c1", "view": "body", "grep": "foo", "context": 1, "offset": 2, "limit": 4}),
    )
    .unwrap();
    assert_eq!(rows(&response), "1- a\n2: foo1\n3- b");
    assert!(text(&response).ends_with("[no more matches in lines 2-5]"));
}

/// A match in a 2,000-character line shows a 500-character window around
/// the match; a long context line shows its start.
#[test]
fn a_long_line_match_shows_a_window_with_elision_markers() {
    let long = format!("{}NEEDLE{}", "x".repeat(1_000), "z".repeat(1_000));
    let body = format!("{}\n{long}", "y".repeat(1_000));
    let response = plain(
        &session(&body),
        json!({"call_id": "c1", "view": "body", "grep": "NEEDLE", "context": 1}),
    )
    .unwrap();
    let window = format!("{}NEEDLE{}", "x".repeat(125), "z".repeat(369));
    assert_eq!(
        rows(&response),
        format!(
            "1- {} [...500 chars]\n2: [...875 chars] {window} [...631 chars]",
            "y".repeat(500)
        )
    );
}

/// Lines of `width` characters where every `every`th line matches `hit`.
fn hits(lines: usize, every: usize, width: usize) -> (String, Vec<usize>) {
    let mut matches = Vec::new();
    let body = (1..=lines)
        .map(|n| {
            let tag = if n % every == 0 {
                matches.push(n);
                "hit"
            } else {
                "ctx"
            };
            let line = format!("{n:04} {tag} ");
            format!("{line}{}", "é".repeat((width - line.len()) / 2))
        })
        .collect::<Vec<_>>()
        .join("\n");
    (body, matches)
}

/// Follow a grep from its first page to the end. Returns the match lines in
/// order and whether a page cut a match's trailing context, or stopped at a
/// block boundary with matches left.
fn follow_grep(run: &Run, entries: &[SessionLogEntry], first: Value) -> (Vec<usize>, bool, bool) {
    let (mut arguments, mut seen) = (first, Vec::new());
    let (mut context_cut, mut block_cut) = (false, false);
    for _ in 0..1_000 {
        let response = run.call(entries, arguments.clone()).unwrap();
        let page: Vec<usize> = rows(&response)
            .lines()
            .filter_map(|row| row.split_once(": ").map(|(n, _)| n.parse().unwrap()))
            .collect();
        assert!(
            !page.is_empty(),
            "a page without a match: {}",
            text(&response)
        );
        seen.extend(page);
        let Some(continuation) = next(&response) else {
            return (seen, context_cut, block_cut);
        };
        if text(&response).contains("context truncated") {
            context_cut = true;
        } else {
            block_cut = true;
        }
        arguments = continuation;
    }
    panic!("grep never finished");
}

#[test]
fn following_grep_continuations_yields_every_match_exactly_once() {
    let (body, matches) = hits(120, 3, 90);
    let entries = session(&body);
    let (mut context_cut, mut block_cut) = (false, false);
    for run in [PLAIN, SCRIPT] {
        for max in [1_024, 1_500, 2_048, 3_000] {
            let (seen, context, block) = follow_grep(
                &run,
                &entries,
                json!({"call_id": "c1", "view": "body", "grep": "hit", "context": 2, "max_output_bytes": max}),
            );
            assert_eq!(seen, matches, "max_output_bytes {max}");
            context_cut |= context;
            block_cut |= block;
        }
    }
    // Both kinds of cut happened and neither lost or repeated a match.
    assert!(context_cut && block_cut, "{context_cut} {block_cut}");
}

#[test]
fn a_grep_continuation_carries_the_search_and_the_remaining_range() {
    let (body, _) = hits(60, 3, 90);
    let entries = session(&body);
    let response = plain(
        &entries,
        json!({"call_id": "c1", "view": "body", "grep": "hit", "context": 1, "offset": 4, "limit": 50, "max_output_bytes": 1_024}),
    )
    .unwrap();
    let continuation = next(&response).expect("more matches");
    let offset = continuation["offset"].as_u64().unwrap();
    assert_eq!(
        continuation,
        json!({
            "call_id": "c1", "view": "body", "index_min": 3, "index_max": 3,
            "max_output_bytes": 1_024, "grep": "hit", "context": 1, "offset": offset, "limit": 54 - offset,
        })
    );
    // Following it to the end searches no further than line 53.
    let (seen, _, _) = follow_grep(&PLAIN, &entries, continuation);
    assert_eq!(seen.last(), Some(&51));
}

// ---- line paging ----

#[test]
fn a_completed_line_page_continues_with_the_next_page_of_the_same_size() {
    let entries = session(SEVEN);
    let response = plain(
        &entries,
        json!({"call_id": "c1", "view": "body", "offset": 3, "limit": 2}),
    )
    .unwrap();
    let continuation = json!({"call_id": "c1", "view": "body", "index_min": 3, "index_max": 3, "offset": 5, "limit": 2});
    assert_eq!(
        text(&response),
        format!(
            "[call_id \"c1\" (bash), entry 3: 7 lines, 19 bytes; lines 3-4]\n3: b\n4: c\n\
             [more lines: continue with {continuation}]"
        )
    );
    let response = plain(&entries, next(&response).unwrap()).unwrap();
    assert_eq!(rows(&response), "5: d\n6: e");
    let response = plain(&entries, next(&response).unwrap()).unwrap();
    assert_eq!(rows(&response), "7: foo2");
    assert!(text(&response).ends_with("[end of body]"));
    assert_eq!(next(&response), None);
}

#[test]
fn a_whole_body_read_numbers_every_line() {
    let response = SCRIPT
        .call(&session(SEVEN), json!({"call_id": "c1", "view": "body"}))
        .unwrap();
    assert_eq!(
        rows(&response),
        "1: a\n2: foo1\n3: b\n4: c\n5: d\n6: e\n7: foo2"
    );
    let structured = &response["structuredContent"];
    assert_eq!(structured["mode"], "lines");
    assert_eq!(
        structured["rows"][1],
        json!({"n": 2, "kind": "line", "text": "foo1"})
    );
    assert_eq!(structured["next"], Value::Null);
}

#[test]
fn a_budget_cut_line_page_continues_with_the_lines_left() {
    let body = numbered_lines("body", 300);
    let entries = session(&body);
    for run in [PLAIN, SCRIPT] {
        let mut arguments = json!({"call_id": "c1", "view": "body", "offset": 11, "limit": 250, "max_output_bytes": 1_024});
        let mut shown = Vec::new();
        let mut first = true;
        loop {
            let response = run.call(&entries, arguments.clone()).unwrap();
            let page = rows(&response);
            let count = page.lines().count();
            assert!(count > 0);
            shown.extend(
                page.lines()
                    .map(|row| row.split_once(": ").unwrap().1.to_string()),
            );
            let continuation = next(&response).expect("the body goes on past line 260");
            if text(&response).contains("[more lines: continue with") {
                // The requested range is done; the next page is the one after it.
                assert_eq!(continuation["offset"], 261);
                assert_eq!(continuation["limit"], arguments["limit"]);
                break;
            }
            if first {
                assert_eq!(
                    continuation,
                    json!({"call_id": "c1", "view": "body", "index_min": 3, "index_max": 3,
                           "max_output_bytes": 1_024, "offset": 11 + count, "limit": 250 - count})
                );
                assert!(text(&response).contains("[cut at max_output_bytes after line"));
                first = false;
            }
            arguments = continuation;
        }
        let expected: Vec<&str> = body.lines().skip(10).take(250).collect();
        assert_eq!(shown, expected);
    }
}

/// A 300 KiB single line in line mode moves to byte paging, and the byte
/// pages put back together are the body, cut between whole characters.
#[test]
fn a_huge_single_line_continues_by_byte_offset_to_the_end() {
    let unit = "abcé漢😀-";
    let body = unit.repeat((300 * 1_024usize).div_ceil(unit.len()));
    assert!(body.len() >= 300 * 1_024);
    let entries = session(&body);
    for (run, max) in [(PLAIN, Some(1_024)), (SCRIPT, Some(1_024)), (PLAIN, None)] {
        let mut arguments = json!({"call_id": "c1", "view": "body"});
        if let Some(max) = max {
            arguments["max_output_bytes"] = json!(max);
        }
        let first = run.call(&entries, arguments).unwrap();
        assert!(
            text(&first).contains("line 1 alone is over max_output_bytes"),
            "{}",
            text(&first)
        );
        let mut rebuilt = rows(&first);
        let mut continuation = next(&first).expect("byte continuation");
        assert!(continuation.get("offset").is_none() && continuation.get("limit").is_none());
        let mut calls = 1;
        loop {
            let offset = continuation["byte_offset"].as_u64().unwrap() as usize;
            assert_eq!(offset, rebuilt.len(), "gap or overlap");
            let response = run.call(&entries, continuation.clone()).unwrap();
            let slice = rows(&response);
            assert!(!slice.is_empty());
            if run.structured {
                assert_eq!(response["structuredContent"]["text"], slice);
                assert_eq!(response["structuredContent"]["byte_offset"], offset);
            }
            rebuilt.push_str(&slice);
            calls += 1;
            assert!(calls < 2_000);
            match next(&response) {
                Some(following) => continuation = following,
                None => break,
            }
        }
        assert_eq!(rebuilt, body);
    }
}

// ---- byte paging ----

#[test]
fn byte_offsets_are_checked_against_the_body() {
    let entries = session("é漢😀ab");
    let call = |arguments| plain(&entries, arguments);
    let error = call(json!({"call_id": "c1", "view": "body", "byte_offset": 1})).unwrap_err();
    assert_eq!(
        error,
        "byte_offset 1 is not at a UTF-8 character boundary; next valid offset is 2"
    );
    let error = call(json!({"call_id": "c1", "view": "body", "byte_offset": 12})).unwrap_err();
    assert_eq!(
        error,
        "byte_offset 12 is past the end of the body (11 bytes)"
    );
    let at_end = call(json!({"call_id": "c1", "view": "body", "byte_offset": 11})).unwrap();
    assert!(text(&at_end).ends_with("[end of body]"));
    assert_eq!(next(&at_end), None);
    let middle =
        call(json!({"call_id": "c1", "view": "body", "byte_offset": 5, "byte_limit": 4})).unwrap();
    assert_eq!(rows(&middle), "😀");
    assert_eq!(
        next(&middle),
        Some(
            json!({"call_id": "c1", "view": "body", "index_min": 3, "index_max": 3, "byte_offset": 9, "byte_limit": 4})
        )
    );
}

// ---- which result ----

#[test]
fn a_multi_result_round_reads_the_named_result() {
    let entries = vec![
        tool_calls(&[("c1", "bash"), ("c2", "fs_read")]),
        result_entry(&[
            ("c1", "bash", text_output("build ok")),
            ("c2", "fs_read", text_output("line one\nline two")),
        ]),
    ];
    let response = plain(&entries, json!({"call_id": "c2", "view": "body"})).unwrap();
    assert!(text(&response).starts_with("[call_id \"c2\" (fs_read), entry 2: 2 lines"));
    assert_eq!(rows(&response), "1: line one\n2: line two");
}

#[test]
fn a_re_logged_result_is_read_from_its_first_entry() {
    let mut entries = session("original");
    entries.push(message(MessageRole::System, "compacted"));
    entries.push(result_entry(&[("c1", "bash", text_output("re-logged"))]));
    let response = SCRIPT
        .call(&entries, json!({"call_id": "c1", "view": "body"}))
        .unwrap();
    assert_eq!(response["structuredContent"]["entry_index"], 3);
    assert_eq!(rows(&response), "1: original");
    // A scan starting after the first copy finds the later one.
    let response = plain(
        &entries,
        json!({"call_id": "c1", "view": "body", "index_min": 4}),
    )
    .unwrap();
    assert_eq!(rows(&response), "1: re-logged");
}

/// Ten messages, then the call at 11 and its result at 12.
fn late_result() -> Vec<SessionLogEntry> {
    let mut entries: Vec<_> = (0..10)
        .map(|i| message(MessageRole::User, &format!("message {i}")))
        .collect();
    entries.push(tool_calls(&[("late", "bash")]));
    entries.push(result_entry(&[("late", "bash", text_output("found it"))]));
    entries
}

#[test]
fn a_capped_scan_says_how_far_it_got_and_its_continuation_reaches_the_result() {
    let entries = late_result();
    let run = Run {
        cap: Some(5),
        headroom: None,
        structured: true,
    };
    let first = run
        .call(
            &entries,
            json!({"call_id": "late", "view": "body", "grep": "found"}),
        )
        .unwrap();
    let continuation = json!({"call_id": "late", "view": "body", "index_min": 6, "grep": "found"});
    assert_eq!(
        text(&first),
        format!(
            "[no result for call_id \"late\" found through entry 5: the scan stopped at its \
             limit]\n[continue scanning with {continuation}]"
        )
    );
    assert_eq!(
        first["structuredContent"],
        json!({"status": "scanning", "call_id": "late", "scanned_through": 5,
               "call_seen_at": null, "next": continuation})
    );
    let second = run.call(&entries, next(&first).unwrap()).unwrap();
    assert_eq!(second["structuredContent"]["status"], "scanning");
    assert_eq!(second["structuredContent"]["scanned_through"], 10);
    let found = run.call(&entries, next(&second).unwrap()).unwrap();
    assert_eq!(found["structuredContent"]["status"], "found");
    assert_eq!(found["structuredContent"]["entry_index"], 12);
    assert_eq!(rows(&found), "1: found it");
    // Scanning cursors leave the end open; a found result's cursors are
    // pinned to its entry, so later pages load that entry alone.
    assert!(first["structuredContent"]["next"]
        .get("index_max")
        .is_none());
    let request = HistoryRead::parse(json!({
        "call_id": "late", "view": "body", "grep": "found", "index_min": 12, "index_max": 12,
    }))
    .unwrap();
    let ReadMode::Sequential(seq) = &request.resolved().mode else {
        panic!("a body read scans a window");
    };
    assert_eq!((seq.index_min, seq.index_max), (Some(12), Some(12)));
}

#[test]
fn a_call_and_result_split_by_the_cap_names_the_calls_entry() {
    let entries = late_result();
    let run = Run {
        cap: Some(11),
        headroom: None,
        structured: false,
    };
    let first = run
        .call(&entries, json!({"call_id": "late", "view": "body"}))
        .unwrap();
    assert!(
        text(&first).contains(
            "through entry 11: the scan stopped at its limit; the call was seen at entry 11"
        ),
        "{}",
        text(&first)
    );
    let found = run.call(&entries, next(&first).unwrap()).unwrap();
    assert_eq!(rows(&found), "1: found it");
}

#[test]
fn a_miss_in_a_whole_scan_is_an_error() {
    let entries = session(SEVEN);
    let error = plain(&entries, json!({"call_id": "zz", "view": "body"})).unwrap_err();
    assert_eq!(error, "no tool result with call_id \"zz\" in entries 1-4");
    let mut entries = entries;
    entries.push(tool_calls(&[("c9", "bash")]));
    let error = plain(&entries, json!({"call_id": "c9", "view": "body"})).unwrap_err();
    assert_eq!(
        error,
        "call \"c9\" (entry 5) has no recorded result in entries 1-5"
    );
}

// ---- arguments ----

#[test]
fn body_arguments_are_validated() {
    let parse = |arguments: Value| HistoryRead::parse(arguments).map(|_| ()).unwrap_err();
    assert!(parse(json!({"view": "body"})).contains("requires call_id"));
    // The schema advertises 500, the event reader's cap; the body view
    // still accepts more lines, and event reads still refuse them.
    HistoryRead::parse(json!({"call_id": "c1", "view": "body", "limit": 100_000}))
        .expect("a body read accepts the body cap");
    assert!(parse(json!({"call_id": "c1", "limit": 501})).contains("limit"));
    for key in ["grep", "context", "byte_limit"] {
        let error = parse(json!({"call_id": "c1", key: 1}));
        assert_eq!(error, format!("{key} requires view=\"body\" and call_id"));
        let error = parse(json!({"view": "outline", key: 1}));
        assert!(error.contains("requires view=\"body\""), "{error}");
    }
    assert_eq!(
        parse(json!({"call_id": "c1", "view": "body", "context": 2})),
        "context requires grep"
    );
    for selectors in [
        json!({"offset": 2, "byte_offset": 0}),
        json!({"grep": "x", "byte_limit": 4}),
        json!({"limit": 2, "byte_offset": 0}),
    ] {
        let mut arguments = json!({"call_id": "c1", "view": "body"});
        arguments
            .as_object_mut()
            .unwrap()
            .extend(selectors.as_object().unwrap().clone());
        assert!(parse(arguments).contains("cannot be combined"));
    }
    for (key, value) in [
        ("jaq", json!(".")),
        ("select", json!("h1")),
        ("content_pointer", json!("/content")),
        ("section", json!("s")),
        ("language", json!("json")),
        ("max_depth", json!(2)),
        ("entry_index", json!(3)),
        ("text_regex", json!("x")),
        ("types", json!(["message"])),
        ("tool_name", json!("bash")),
        ("head_lines", json!(5)),
        ("tail_lines", json!(5)),
    ] {
        let error = parse(json!({"call_id": "c1", "view": "body", key: value}));
        assert!(
            error.starts_with(&format!("view=\"body\" cannot be combined with {key}:")),
            "{key}: {error}"
        );
    }
    assert!(parse(json!({"call_id": "c1", "view": "body", "grep": "("}))
        .starts_with("invalid grep regex"));
    for (arguments, expected) in [
        (
            json!({"grep": "x", "context": 101}),
            "context must be between 0 and 100",
        ),
        (
            json!({"limit": 0}),
            "limit must be between 1 and 100000 body lines",
        ),
        (
            json!({"limit": 100_001}),
            "limit must be between 1 and 100000 body lines",
        ),
        (
            json!({"offset": 0}),
            "offset must be a body line number, 1 or more",
        ),
        (
            json!({"byte_offset": 0, "byte_limit": 0}),
            "byte_limit must be greater than zero",
        ),
        (
            json!({"unknown": 1}),
            "invalid arguments: unknown field `unknown`",
        ),
    ] {
        let mut full = json!({"call_id": "c1", "view": "body"});
        full.as_object_mut()
            .unwrap()
            .extend(arguments.as_object().unwrap().clone());
        let error = parse(full);
        assert!(error.starts_with(expected), "{arguments}: {error}");
    }
    // Event reads keep their own limit.
    assert_eq!(
        parse(json!({"limit": 501})),
        "limit must be between 1 and 500"
    );
    let error = plain(
        &session(SEVEN),
        json!({"call_id": "c1", "view": "body", "offset": 9}),
    )
    .unwrap_err();
    assert_eq!(error, "offset 9 is past the end of the body (7 lines)");
}

/// `limit: 2` with `call_id` and no `view` is still two YAML events.
#[test]
fn the_old_pointer_arguments_still_read_events() {
    let page = read(
        &session(SEVEN),
        json!({"index_min": 2, "limit": 2, "call_id": "c1"}),
    )
    .unwrap();
    assert_eq!(indexes(&page), [2, 3]);
    assert!(page["events"][1]["text"]
        .as_str()
        .unwrap()
        .starts_with("type: tool_results"));
}

// ---- budget ----

/// Text that grows when escaped twice: quotes, backslashes, control
/// characters, newlines and multibyte characters.
fn dense_lines(lines: usize) -> String {
    (0..lines)
        .map(|n| format!("{n} \"q\" \\ \u{1}\té漢😀 <tag> & more"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn every_body_response_fits_the_budget_in_both_modes() {
    let entries = session(&dense_lines(4_000));
    for structured in [false, true] {
        for max in [Some(1_024), None] {
            let run = Run {
                cap: None,
                headroom: None,
                structured,
            };
            let mut base = json!({"call_id": "c1", "view": "body"});
            if let Some(max) = max {
                base["max_output_bytes"] = json!(max);
            }
            let budget = max.unwrap_or(32_768);
            for extra in [
                json!({}),
                json!({"grep": "q", "context": 3}),
                json!({"offset": 100, "limit": 3_000}),
                json!({"byte_offset": 7}),
            ] {
                let mut arguments = base.clone();
                arguments
                    .as_object_mut()
                    .unwrap()
                    .extend(extra.as_object().unwrap().clone());
                let response = run.call(&entries, arguments).unwrap();
                // The budget was used, not just respected.
                assert!(output_len(&response) > budget * 3 / 4, "{extra}");
                // `max_output_bytes` is repeated only when it was supplied.
                let continuation = next(&response).expect("more to read");
                assert_eq!(
                    continuation.get("max_output_bytes").and_then(Value::as_u64),
                    max.map(|m| m as u64)
                );
            }
            // A capped miss fits too.
            let capped = Run {
                cap: Some(2),
                ..run
            };
            let scanning = capped.call(&entries, base.clone()).unwrap();
            assert!(text(&scanning).starts_with("[no result"));
        }
    }
}

#[test]
fn a_budget_too_small_for_the_header_is_an_error() {
    let (id, mut entries) = long_id_session(1_200, SEVEN);
    let arguments = json!({"call_id": id, "view": "body", "max_output_bytes": 1_024});
    let error = plain(&entries, arguments.clone()).unwrap_err();
    assert_eq!(
        error,
        "the body header, continuation note and one character of the body do not fit \
         max_output_bytes 1024; retry with a larger max_output_bytes"
    );
    let capped = Run {
        cap: Some(1),
        ..SCRIPT
    };
    assert_eq!(capped.call(&entries, arguments).unwrap_err(), error);

    // Held to 4 KiB by the clamp: narrowing, not a larger budget, helps.
    let id = "i".repeat(5_000);
    entries[2] = result_entry(&[(&id, "bash", text_output(SEVEN))]);
    let clamped = Run {
        cap: None,
        headroom: Some(ContextHeadroom {
            threshold_tokens: 150_000,
            used_tokens: 400_000,
        }),
        structured: false,
    };
    let error = clamped
        .call(
            &entries,
            json!({"call_id": id, "view": "body", "max_output_bytes": 307_200}),
        )
        .unwrap_err();
    assert!(error.contains("do not fit the 4096 bytes"), "{error}");
    assert!(error.contains("compaction threshold"), "{error}");
    assert!(
        error.contains("instead of raising max_output_bytes"),
        "{error}"
    );
}

/// A session whose one result has a `call_id` of `id_len` bytes, so the
/// header alone outgrows a small budget.
fn long_id_session(id_len: usize, body: &str) -> (String, Vec<SessionLogEntry>) {
    let id = "i".repeat(id_len);
    let mut entries = session(body);
    entries[1] = tool_calls(&[(id.as_str(), "bash")]);
    entries[2] = result_entry(&[(&id, "bash", text_output(body))]);
    (id, entries)
}

#[test]
fn pages_without_body_text_are_held_to_the_budget_too() {
    let clamped = |structured| Run {
        cap: None,
        headroom: Some(ContextHeadroom {
            threshold_tokens: 150_000,
            used_tokens: 400_000,
        }),
        structured,
    };
    for structured in [false, true] {
        let run = Run {
            structured,
            ..PLAIN
        };
        // An empty body (lines and grep) and a byte read at its end: no
        // body text to cut, so only the header and note decide.
        let cases = [
            ("", json!({})),
            ("", json!({"grep": "x"})),
            (SEVEN, json!({"byte_offset": SEVEN.len()})),
        ];
        for (body, extra) in cases {
            let (id, entries) = long_id_session(1_200, body);
            let mut arguments = json!({"call_id": id, "view": "body", "max_output_bytes": 1_024});
            arguments
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            let error = run.call(&entries, arguments).unwrap_err();
            assert!(error.contains("max_output_bytes 1024"), "{extra}: {error}");

            let (id, entries) = long_id_session(5_000, body);
            let mut arguments = json!({"call_id": id, "view": "body"});
            arguments
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            let error = clamped(structured).call(&entries, arguments).unwrap_err();
            assert!(
                error.contains("do not fit the 4096 bytes"),
                "{extra}: {error}"
            );
        }
    }
}

#[test]
fn an_empty_body_ends_in_the_mode_asked_for() {
    let entries = session("");
    let response = SCRIPT
        .call(
            &entries,
            json!({"call_id": "c1", "view": "body", "grep": "x"}),
        )
        .unwrap();
    assert_eq!(
        text(&response),
        "[call_id \"c1\" (bash), entry 3: 0 lines, 0 bytes; empty body]\n[end of body]"
    );
    assert_eq!(
        response["structuredContent"],
        json!({
            "status": "found",
            "call_id": "c1",
            "tool": "bash",
            "entry_index": 3,
            "total_lines": 0,
            "total_bytes": 0,
            "mode": "grep",
            "matches": 0,
            "breaks_before": [],
            "context_truncated": false,
            "rows": [],
            "truncated": false,
            "next": null,
        })
    );
    let response = SCRIPT
        .call(&entries, json!({"call_id": "c1", "view": "body"}))
        .unwrap();
    assert_eq!(response["structuredContent"]["mode"], "lines");
    assert_eq!(response["structuredContent"]["rows"], json!([]));
}

#[test]
fn null_fields_of_other_views_read_as_omitted_in_a_body_read() {
    let response = plain(
        &session(SEVEN),
        json!({
            "call_id": "c1",
            "view": "body",
            "jaq": null,
            "select": null,
            "types": null,
            "entry_index": null,
            "byte_offset": null,
            "byte_limit": null,
            "context": null,
            "head_lines": null,
        }),
    )
    .unwrap();
    assert_eq!(
        rows(&response),
        "1: a\n2: foo1\n3: b\n4: c\n5: d\n6: e\n7: foo2"
    );
}

#[test]
fn a_clamped_body_read_says_so_and_continues_with_the_callers_budget() {
    let entries = session(&numbered_lines("body", 500));
    let run = Run {
        cap: None,
        headroom: Some(ContextHeadroom {
            threshold_tokens: 150_000,
            used_tokens: 400_000,
        }),
        structured: true,
    };
    let response = run
        .call(
            &entries,
            json!({"call_id": "c1", "view": "body", "max_output_bytes": 65_536}),
        )
        .unwrap();
    assert!(output_len(&response) <= 4_096);
    let header = text(&response).lines().next().unwrap();
    assert!(
        header.ends_with("; held to 4096 of 65536 bytes to leave room before compaction]"),
        "{header}"
    );
    assert_eq!(
        response["structuredContent"]["budget"],
        json!({"requested": 65_536, "applied": 4_096, "reason": "context_headroom"})
    );
    assert_eq!(next(&response).unwrap()["max_output_bytes"], 65_536);
}

// ---- search-first hints ----

/// The JSON object that follows `marker` in `text`.
fn arguments_after(text: &str, marker: &str) -> Value {
    let at = text
        .find(marker)
        .unwrap_or_else(|| panic!("no `{marker}` in {text}"))
        + marker.len();
    serde_json::Deserializer::from_str(&text[at..])
        .into_iter::<Value>()
        .next()
        .expect("arguments follow the marker")
        .expect("arguments are JSON")
}

/// A session whose result `c1` (entry 3, after the call at entry 2) is large
/// enough to be listed, with a needle at line 500, and the message the
/// archive keeps for it.
fn archived_session() -> (Vec<SessionLogEntry>, harnx_core::message::Message) {
    use harnx_core::message::{Message, MessageContent, MessageContentToolCalls};
    use harnx_core::tool::ToolResult;
    let body: String = (1..=1_000)
        .map(|n| {
            if n == 500 {
                "the needle is here".to_string()
            } else {
                format!("filler line {n}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let result = ToolResult::new(
        ToolCall::new("bash".to_string(), json!({}), Some("c1".to_string()), None),
        text_output(&body),
    );
    let content = MessageContent::ToolCalls(MessageContentToolCalls::new(
        vec![result],
        String::new(),
        None,
    ));
    let mut message = Message::new(MessageRole::Tool, content);
    // The message records the call's entry (2).
    message.log_seq = Some(2);
    (session(&body), message)
}

/// The search arguments the earlier-results list and the repeat-guard pointer
/// hand out run unchanged through the history tool, with only the regex
/// placeholder replaced, and return the matching rows.
#[test]
fn the_search_arguments_the_footer_and_the_pointer_give_return_matched_rows() {
    use harnx_core::loop_guard::{search_arguments, EarlierResult, HISTORY_TOOL};
    let (entries, message) = archived_session();
    let footer = crate::config::session::earlier_results::earlier_results_note(&[message], true)
        .expect("a large result is listed");
    let from_footer = arguments_after(&footer, "search with ");

    let earlier = EarlierResult {
        call_id: Some("c1".into()),
        tool: "bash".into(),
        bytes: 12_000,
        sha256: "ab".repeat(32),
    };
    let pointer = earlier.pointer_output(&json!("body"), Some(2));
    let note = harnx_core::loop_guard::pointer_note(&pointer).unwrap();
    let from_pointer = arguments_after(
        note,
        &format!("To find something in it, call `{HISTORY_TOOL}` with "),
    );

    let expected = search_arguments(Some(2), Some("c1")).unwrap();
    assert_eq!(from_footer, expected);
    assert_eq!(from_pointer, expected);
    assert_eq!(expected["view"], "body");

    for given in [from_footer, from_pointer] {
        // Only the placeholder changes; every other field is as given.
        let mut arguments = given.clone();
        arguments["grep"] = json!("needle");
        let response = plain(&entries, arguments).expect("the given arguments are valid");
        assert!(
            text(&response).contains("500: the needle is here"),
            "{}",
            text(&response)
        );
        assert!(next(&response).is_none(), "{}", text(&response));
        // The arguments as given, placeholder included, are a valid request.
        plain(&entries, given).expect("the placeholder is a valid regex");
    }
}

mod edges;
mod lookup;
mod pairing;
