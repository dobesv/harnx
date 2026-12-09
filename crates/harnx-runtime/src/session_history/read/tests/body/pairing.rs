//! Legacy id-less results: the body view pairs one with a call exactly when
//! replay does, so a transcript `call_id` always reads back and an
//! unanswered call never reads another call's output.

use super::*;
use crate::config::session::{is_synthetic_tool_result, replay_log_entries_for_external};
use harnx_core::message::MessageContent;

/// A `tool_results` entry whose results carry no call ids.
fn idless(texts: &[&str]) -> SessionLogEntry {
    let mut entry = result_entry(
        &texts
            .iter()
            .map(|text| ("", "bash", text_output(text)))
            .collect::<Vec<_>>(),
    );
    let SessionLogEntry::ToolResults { results, .. } = &mut entry else {
        unreachable!()
    };
    for result in results {
        result.id = None;
    }
    entry
}

/// Whether replay gives `call_id` a result from the log rather than a
/// placeholder, which is when the transcript names the call's id.
fn replay_pairs(entries: &[SessionLogEntry], call_id: &str) -> bool {
    let raw: Vec<(usize, SessionLogEntry)> = entries.iter().cloned().enumerate().collect();
    let session = replay_log_entries_for_external(&raw, "test", false).expect("replay");
    let result = session
        .compressed_messages
        .iter()
        .chain(&session.messages)
        .filter_map(|message| match &message.content {
            MessageContent::ToolCalls(calls) => Some(calls.tool_results.iter()),
            _ => None,
        })
        .flatten()
        .find(|result| result.call.id.as_deref() == Some(call_id))
        .expect("replay has the call");
    !is_synthetic_tool_result(result)
}

#[test]
fn an_unanswered_call_is_not_paired_with_a_later_rounds_result() {
    let compress = SessionLogEntry::Compress {
        prompt: "summary".into(),
    };
    // Each case opens a round for `a`, puts something between it and an
    // id-less result, and says whether that result is still `a`'s.
    let cases: Vec<(&str, Option<SessionLogEntry>, bool)> = vec![
        ("a later round", Some(tool_calls(&[("b", "bash")])), false),
        (
            "an assistant reply",
            Some(message(MessageRole::Assistant, "done")),
            false,
        ),
        ("compaction", Some(compress), false),
        ("a clear", Some(SessionLogEntry::Clear), false),
        (
            "a user message",
            Some(message(MessageRole::User, "still there?")),
            true,
        ),
        ("nothing", None, true),
    ];
    for (between, entry, paired) in cases {
        let mut entries = vec![
            message(MessageRole::User, "go"),
            tool_calls(&[("a", "bash")]),
        ];
        entries.extend(entry);
        entries.push(idless(&["later output"]));
        let read = plain(&entries, json!({"call_id": "a", "view": "body"}));
        assert_eq!(read.is_ok(), paired, "{between}: {read:?}");
        if let Ok(response) = read {
            assert_eq!(rows(&response), "1: later output", "{between}");
        }
        // After a clear the round is gone from replay altogether.
        if between != "a clear" {
            assert_eq!(replay_pairs(&entries, "a"), paired, "{between}");
        }
    }
}

#[test]
fn interleaved_rounds_pair_each_id_less_result_with_its_own_round() {
    let entries = vec![
        message(MessageRole::User, "go"),
        tool_calls(&[("a", "bash")]),
        tool_calls(&[("b", "bash"), ("c", "bash")]),
        idless(&["b output", "c output"]),
        tool_calls(&[("d", "bash")]),
        message(MessageRole::User, "queued"),
        idless(&["d output"]),
    ];
    let error = plain(&entries, json!({"call_id": "a", "view": "body"})).unwrap_err();
    assert_eq!(
        error,
        "call \"a\" (entry 2) has no recorded result in entries 1-7"
    );
    assert!(!replay_pairs(&entries, "a"));
    for (call, output) in [("b", "b output"), ("c", "c output"), ("d", "d output")] {
        let response = plain(&entries, json!({"call_id": call, "view": "body"})).unwrap();
        assert_eq!(rows(&response), format!("1: {output}"), "{call}");
        assert!(replay_pairs(&entries, call), "{call}");
    }
}

#[test]
fn an_open_legacy_round_survives_every_scan_cap_before_its_result() {
    // Calls at 3; user messages wait behind the open round, and its id-less
    // result is at 8. With a cap of 2, three scans stop before the result,
    // two of them after the calls entry has left the window.
    let entries = vec![
        message(MessageRole::User, "one"),
        message(MessageRole::User, "two"),
        tool_calls(&[("c0", "bash"), ("c1", "bash")]),
        message(MessageRole::User, "three"),
        message(MessageRole::User, "four"),
        message(MessageRole::User, "five"),
        message(MessageRole::User, "six"),
        idless(&["first", "paired\nlate"]),
    ];
    let run = Run {
        cap: Some(2),
        headroom: None,
        structured: true,
    };
    let mut arguments = json!({"call_id": "c1", "view": "body", "limit": 1});
    let mut scans = Vec::new();
    let found = loop {
        let response = run.call(&entries, arguments).unwrap();
        let structured = &response["structuredContent"];
        if structured["status"] != "scanning" {
            break response;
        }
        scans.push(structured["scanned_through"].as_u64().unwrap());
        let following = next(&response).unwrap();
        if structured["scanned_through"].as_u64() >= Some(3) {
            assert_eq!(
                round(&following),
                json!({"entry": 3, "calls": ["c0", "c1"]})
            );
        } else {
            assert!(following.get("open_round").is_none(), "{following}");
        }
        arguments = following;
    };
    assert_eq!(scans, [2, 4, 6]);
    assert_eq!(found["structuredContent"]["status"], "found");
    assert_eq!(rows(&found), "1: paired");
    // The next page starts at the window where the result was found and
    // carries the round on, so it pairs the same result.
    let following = next(&found).unwrap();
    assert_eq!(following["index_min"], 7);
    assert_eq!(following["index_max"], 8);
    assert_eq!(
        round(&following),
        json!({"entry": 3, "calls": ["c0", "c1"]})
    );
    let second = run.call(&entries, following).unwrap();
    assert_eq!(rows(&second), "2: late");
}

#[test]
fn a_round_closed_before_the_cap_is_not_carried_on() {
    // The open round from entry 1 closes at the next calls entry, so its
    // later id-less result belongs to no call and the scan carries nothing.
    let entries = vec![
        tool_calls(&[("c1", "bash")]),
        tool_calls(&[("c2", "bash")]),
        message(MessageRole::User, "wait"),
        idless(&["not c1's"]),
    ];
    let run = Run {
        cap: Some(2),
        headroom: None,
        structured: true,
    };
    let first = run
        .call(&entries, json!({"call_id": "c1", "view": "body"}))
        .unwrap();
    let following = next(&first).unwrap();
    assert!(following.get("open_round").is_none(), "{following}");
    let error = run.call(&entries, following).unwrap_err();
    assert!(
        error.starts_with("no tool result with call_id \"c1\""),
        "{error}"
    );
}

#[test]
fn open_round_is_checked_and_only_for_the_body_view() {
    let entries = session("body");
    for (arguments, expected) in [
        (
            json!({"call_id": "c1", "view": "body", "index_min": 3, "open_round": r#"{"entry": 2, "calls": ["other"]}"#}),
            "open_round does not hold call_id \"c1\"",
        ),
        (
            json!({"call_id": "c1", "view": "body", "index_min": 2, "open_round": r#"{"entry": 2, "calls": ["c1"]}"#}),
            "open_round must come from before index_min",
        ),
        (
            json!({"call_id": "c1", "view": "body", "open_round": r#"{"entry": 2, "calls": ["c1"]}"#}),
            "open_round must come from before index_min",
        ),
        (
            json!({"call_id": "c1", "view": "body", "index_min": 3, "open_round": "{\"entry\": 2}"}),
            "open_round is not one a body read's continuation wrote",
        ),
        (
            json!({"call_id": "c1", "view": "body", "index_min": 3, "open_round": r#"{"entry": 1, "calls": ["c1"]}"#}),
            "open_round does not match the tool calls logged at entry 1",
        ),
        (
            json!({"call_id": "c1", "view": "body", "index_min": 3, "open_round": r#"{"entry": 2, "calls": ["c1", "c2"]}"#}),
            "open_round does not match the tool calls logged at entry 2",
        ),
        // Well formed, but no calls entry exists at 8 and index_min starts at 9.
        (
            json!({"call_id": "c1", "view": "body", "index_min": 9, "open_round": r#"{"entry": 8, "calls": ["c1"]}"#}),
            "open_round does not match the tool calls logged at entry 8",
        ),
    ] {
        let error = PLAIN.call(&entries, arguments).unwrap_err();
        assert!(error.starts_with(expected), "{error}");
    }
    let error =
        HistoryRead::parse(json!({"open_round": r#"{"entry": 2, "calls": ["c1"]}"#})).unwrap_err();
    assert!(error.starts_with("open_round requires view"), "{error}");
}

/// The `open_round` a continuation carries, parsed from its JSON text.
fn round(arguments: &Value) -> Value {
    serde_json::from_str(arguments["open_round"].as_str().expect("open_round text"))
        .expect("open_round JSON")
}

#[test]
fn a_system_message_closes_a_round_unless_the_session_has_agent_instructions() {
    // Replay skips system messages when the session has agent
    // instructions, so the round stays open across one only then.
    let entries = vec![
        message(MessageRole::User, "go"),
        tool_calls(&[("a", "bash")]),
        message(MessageRole::System, "a note from the runtime"),
        idless(&["a output"]),
    ];
    for instructions in [false, true] {
        let mut request =
            HistoryRead::parse(json!({"call_id": "a", "view": "body"})).expect("a body read");
        request.set_agent_instructions(instructions);
        let body = request.body.as_ref().expect("a body read");
        let read = body.respond(scan(&entries, &request, None), &request.budget, false);
        match read {
            Ok(response) => {
                assert!(instructions, "{response}");
                assert_eq!(rows(&response), "1: a output");
            }
            Err(error) => {
                assert!(!instructions, "{error}");
                assert!(error.contains("has no recorded result"), "{error}");
            }
        }
    }
    // Replay without agent instructions agrees.
    assert!(!replay_pairs(&entries, "a"));
}

/// Follow a body read's scanning continuations to the end, returning each
/// continuation's `open_round` (parsed) and the final result.
fn scan_to_end(
    run: &Run,
    entries: &[SessionLogEntry],
) -> (Vec<Option<Value>>, Result<Value, String>) {
    let mut arguments = json!({"call_id": "c1", "view": "body"});
    let mut rounds = Vec::new();
    loop {
        let response = match run.call(entries, arguments) {
            Ok(response) => response,
            Err(error) => return (rounds, Err(error)),
        };
        if response["structuredContent"]["status"] != "scanning" {
            return (rounds, Ok(response));
        }
        let following = next(&response).unwrap();
        rounds.push(following.get("open_round").map(|_| round(&following)));
        arguments = following;
    }
}

#[test]
fn a_clear_inside_a_capped_scan_drops_the_open_round() {
    // The call's round is open when the clear arrives at entry 2; with a
    // cap of 2 the scan stops right after it. Replay forgets the round, so
    // the later id-less result belongs to no call.
    let entries = vec![
        tool_calls(&[("c1", "bash")]),
        SessionLogEntry::Clear,
        message(MessageRole::User, "fresh start"),
        idless(&["not c1's"]),
    ];
    let run = Run {
        cap: Some(2),
        headroom: None,
        structured: true,
    };
    let (rounds, end) = scan_to_end(&run, &entries);
    assert_eq!(rounds, [None]);
    let error = end.unwrap_err();
    assert!(
        error.starts_with("no tool result with call_id \"c1\""),
        "{error}"
    );
}

#[test]
fn a_carried_open_round_is_dropped_once_a_later_scan_closes_it() {
    // The round is open when the first scan stops, so its continuation
    // carries it; the next scan sees an assistant reply close it, and the
    // continuation after that must not carry it again.
    let entries = vec![
        message(MessageRole::User, "go"),
        tool_calls(&[("c1", "bash")]),
        message(MessageRole::User, "queued"),
        message(MessageRole::Assistant, "gave up"),
        message(MessageRole::User, "later"),
        idless(&["not c1's"]),
    ];
    let run = Run {
        cap: Some(2),
        headroom: None,
        structured: true,
    };
    let (rounds, end) = scan_to_end(&run, &entries);
    assert_eq!(rounds, [Some(json!({"entry": 2, "calls": ["c1"]})), None]);
    assert!(end.is_err(), "{end:?}");
    assert!(!replay_pairs(&entries, "c1"));
}

#[test]
fn an_open_round_closed_before_index_min_is_refused() {
    // The calls entry at 2 and its ids are genuine, but each of these
    // closes the round at 3, so the id-less result at 5 is not c1's.
    for closer in [
        message(MessageRole::Assistant, "gave up"),
        tool_calls(&[("c2", "bash")]),
        SessionLogEntry::Clear,
    ] {
        // Replay drops a cleared call altogether, so only the others leave
        // a placeholder to compare.
        let cleared = matches!(closer, SessionLogEntry::Clear);
        let entries = vec![
            message(MessageRole::User, "go"),
            tool_calls(&[("c1", "bash")]),
            closer,
            message(MessageRole::User, "later"),
            idless(&["not c1's"]),
        ];
        assert!(cleared || !replay_pairs(&entries, "c1"));
        for cap in [None, Some(1)] {
            let run = Run {
                cap,
                headroom: None,
                structured: true,
            };
            let error = run
                .call(
                    &entries,
                    json!({"call_id": "c1", "view": "body", "index_min": 4,
                        "open_round": r#"{"entry": 2, "calls": ["c1"]}"#}),
                )
                .unwrap_err();
            assert!(
                error.starts_with("open_round's round (entry 2) was closed at entry 3"),
                "{error}"
            );
        }
    }
}

#[test]
fn a_result_found_by_id_drops_the_carried_open_round() {
    // The round is open when the first scans stop, so they carry it, but
    // the result at 5 is found by its id. Its page continuations pin both
    // bounds to entry 5 and need no round: carrying one would make each
    // page re-check the log back to entry 2.
    let entries = vec![
        message(MessageRole::User, "go"),
        tool_calls(&[("c0", "bash"), ("c1", "bash")]),
        message(MessageRole::User, "queued"),
        message(MessageRole::User, "queued too"),
        result_entry(&[("c1", "bash", text_output("one\ntwo"))]),
    ];
    let run = Run {
        cap: Some(2),
        headroom: None,
        structured: true,
    };
    let mut arguments = json!({"call_id": "c1", "view": "body", "limit": 1});
    let mut carried = Vec::new();
    let found = loop {
        let response = run.call(&entries, arguments).unwrap();
        if response["structuredContent"]["status"] != "scanning" {
            break response;
        }
        let following = next(&response).unwrap();
        carried.push(following.get("open_round").is_some());
        arguments = following;
    };
    assert_eq!(carried, [true, true]);
    assert_eq!(rows(&found), "1: one");
    let following = next(&found).unwrap();
    assert!(following.get("open_round").is_none(), "{following}");
    assert_eq!(
        (&following["index_min"], &following["index_max"]),
        (&json!(5), &json!(5))
    );
    let second = run.call(&entries, following).unwrap();
    assert_eq!(rows(&second), "2: two");
}
