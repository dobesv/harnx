//! A history request run against windows built in the test, the way the
//! provider runs it against the active session's log.

use super::*;
use crate::nats_session_log::{deserialize_entry, serialize_entry};
use harnx_core::message::{ImageUrl, MessageContent, MessageContentPart, MessageRole};
use harnx_core::session::ToolOutput;
use harnx_core::tool::ToolCall;
use serde_json::json;

mod body;
mod budget;

fn message(role: MessageRole, text: &str) -> SessionLogEntry {
    SessionLogEntry::Message {
        id: None,
        role,
        content: MessageContent::Text(text.to_string()),
        timestamp: None,
        fence_token: None,
    }
}

/// One round's calls, as `(call id, tool name)`.
fn tool_calls(calls: &[(&str, &str)]) -> SessionLogEntry {
    SessionLogEntry::ToolCalls {
        text: "running tools".to_string(),
        thought: None,
        calls: calls
            .iter()
            .map(|(id, name)| {
                ToolCall::new(
                    name.to_string(),
                    json!({"target": format!("argument of {id}")}),
                    Some(id.to_string()),
                    None,
                )
            })
            .collect(),
        timestamp: None,
        fence_token: None,
    }
}

/// One round's results, as `(call id, tool name, output text)`.
fn tool_results(results: &[(&str, &str, &str)]) -> SessionLogEntry {
    SessionLogEntry::ToolResults {
        handoff_selection: None,
        results: results
            .iter()
            .map(|(id, name, text)| ToolOutput {
                id: Some(id.to_string()),
                name: name.to_string(),
                output: json!(text),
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

fn numbered_lines(label: &str, count: usize) -> String {
    (0..count)
        .map(|line| format!("{label} output line {line:05} with some filler text\n"))
        .collect()
}

/// What the provider's load returns for `request`: every entry for a page
/// (the reader applies the index range itself), or the one entry a
/// continuation names. Indexes start at 1, like stream sequences.
fn window(entries: &[SessionLogEntry], request: &HistoryRead) -> LoadedWindow {
    let indexed = entries
        .iter()
        .cloned()
        .enumerate()
        .map(|(position, entry)| (position as u64 + 1, entry));
    match request.resolved().mode {
        ReadMode::Sequential(_) => LoadedWindow::Sequential {
            entries: indexed.collect(),
            capped: false,
            scanned_through: (!entries.is_empty()).then_some(entries.len() as u64),
        },
        ReadMode::Continuation { entry_index, .. } => LoadedWindow::Continuation {
            entries: indexed.filter(|(index, _)| *index == entry_index).collect(),
        },
    }
}

fn read(entries: &[SessionLogEntry], arguments: Value) -> Result<Value, String> {
    let request = HistoryRead::parse(arguments)?;
    request.page(window(entries, &request), false)
}

fn build_round() -> Vec<SessionLogEntry> {
    vec![
        message(MessageRole::User, "please run the build"),
        tool_calls(&[("c1", "bash"), ("c2", "fs_read")]),
        tool_results(&[
            ("c1", "bash", "build ok"),
            ("c2", "fs_read", "contents of the makefile"),
        ]),
        message(MessageRole::Assistant, "the build passed"),
    ]
}

fn indexes(page: &Value) -> Vec<u64> {
    page["events"]
        .as_array()
        .expect("events array")
        .iter()
        .map(|event| event["index"].as_u64().expect("event index"))
        .collect()
}

#[test]
fn a_page_lists_entries_with_their_index_type_and_yaml_text() {
    let entries = build_round();
    let page = read(&entries, json!({})).expect("page");
    assert_eq!(indexes(&page), [1, 2, 3, 4]);
    assert_eq!(page["events"][0]["type"], "message");
    assert_eq!(
        page["events"][0]["text"],
        serialize_entry(&entries[0]).expect("render")
    );
    assert_eq!(page["events"][0]["complete"], true);
    assert_eq!(page["truncated"], false);
    assert_eq!(page["next_index"], Value::Null);
    assert_eq!(page["omitted_ranges"], json!([]));
}

#[test]
fn filters_select_entries_and_limit_reports_where_to_continue() {
    let entries = build_round();
    let messages = read(&entries, json!({"types": ["message"]})).expect("types");
    assert_eq!(indexes(&messages), [1, 4]);
    let by_tool = read(&entries, json!({"tool_name": "fs_read"})).expect("tool_name");
    assert_eq!(indexes(&by_tool), [2, 3]);
    let ranged = read(&entries, json!({"index_min": 3, "index_max": 4})).expect("range");
    assert_eq!(indexes(&ranged), [3, 4]);

    let first = read(&entries, json!({"text_regex": "build", "limit": 1})).expect("limit");
    assert_eq!(indexes(&first), [1]);
    assert_eq!(first["truncated"], true);
    assert_eq!(first["next_index"], 3);
    let rest = read(&entries, json!({"text_regex": "build", "index_min": 3})).expect("next page");
    assert_eq!(indexes(&rest), [3, 4]);
    assert_eq!(rest["truncated"], false);
}

#[test]
fn text_regex_finds_an_image_attachment_by_its_marker() {
    let image = |cid: &str| SessionLogEntry::Message {
        id: None,
        role: MessageRole::User,
        content: MessageContent::Array(vec![MessageContentPart::ImageUrl {
            image_url: ImageUrl {
                url: format!("cid:{cid}"),
            },
        }]),
        timestamp: None,
        fence_token: None,
    };
    let entries = [image("first-image"), image("second-image")];
    let page = read(&entries, json!({"text_regex": "attachment: cid:second"})).expect("page");
    assert_eq!(indexes(&page), [2]);
}

#[test]
fn entries_before_a_compress_boundary_stay_readable() {
    let entries = vec![
        message(MessageRole::User, "original question"),
        SessionLogEntry::Compress {
            prompt: "summary so far".to_string(),
        },
        message(MessageRole::Assistant, "recent answer"),
    ];
    let page = read(&entries, json!({})).expect("page");
    assert_eq!(indexes(&page), [1, 2, 3]);
    assert_eq!(page["events"][1]["type"], "compress");
    let original = page["events"][0]["text"].as_str().expect("text");
    assert!(original.contains("original question"), "{original}");
}

#[test]
fn an_oversized_result_is_cut_to_the_byte_budget_with_omitted_ranges() {
    // Five results of about 250 KB each: over a megabyte of entry text.
    let big = numbered_lines("big", 5_000);
    let entries: Vec<_> = (0..5)
        .map(|round| tool_results(&[(&format!("c{round}"), "bash", &big)]))
        .collect();
    assert!(big.len() > 200_000);

    for (arguments, budget) in [
        (json!({}), 131_072),
        (json!({"max_output_bytes": 4096}), 4096),
    ] {
        let page = read(&entries, arguments).expect("bounded page");
        let size = page.to_string().len();
        assert!(size <= budget, "{size} bytes exceeds {budget}");
        assert_eq!(page["truncated"], true);
        let events = page["events"].as_array().expect("events");
        assert!(!events.is_empty());
        assert_eq!(events[0]["complete"], false);
        let omitted = page["omitted_ranges"].as_array().expect("omitted ranges");
        assert_eq!(omitted[0]["entry_index"], 1);
        assert!(omitted[0]["start"].as_u64() < omitted[0]["end"].as_u64());
        // Entries the page had no room for are reachable from next_index.
        let delivered = events.len() as u64;
        let expected_next = (delivered < 5).then_some(delivered + 1);
        assert_eq!(page["next_index"].as_u64(), expected_next);
    }
}

#[test]
fn call_id_projects_a_multi_result_round_to_one_result() {
    let entries = build_round();
    let page = read(&entries, json!({"call_id": "c2"})).expect("call page");
    assert_eq!(indexes(&page), [2, 3]);

    let events = page["events"].as_array().expect("events");
    let rendered = |event: &Value| {
        let text = event["text"].as_str().expect("event text").to_string();
        deserialize_entry(text.as_bytes()).expect("event text is the entry's YAML")
    };
    match rendered(&events[0]) {
        SessionLogEntry::ToolCalls { calls, .. } => {
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].id.as_deref(), Some("c2"));
            assert_eq!(calls[0].name, "fs_read");
        }
        other => panic!("expected tool_calls, got {other:?}"),
    }
    match rendered(&events[1]) {
        SessionLogEntry::ToolResults { results, .. } => {
            assert_eq!(results.len(), 1);
            assert_eq!(results[0].id.as_deref(), Some("c2"));
            assert_eq!(results[0].output, json!("contents of the makefile"));
        }
        other => panic!("expected tool_results, got {other:?}"),
    }

    let unknown = read(&entries, json!({"call_id": "missing"})).expect("empty page");
    assert_eq!(unknown["events"], json!([]));
    assert_eq!(unknown["truncated"], false);
}

#[test]
fn continuation_with_call_id_returns_the_omitted_bytes_of_the_projected_text() {
    let wanted = numbered_lines("wanted", 2_000);
    let other = numbered_lines("other", 2_000);
    let entries = vec![tool_results(&[
        ("c1", "bash", &other),
        ("c2", "bash", &wanted),
    ])];
    // The text every offset below refers to: the entry holding only c2.
    let projected = serialize_entry(&tool_results(&[("c2", "bash", &wanted)])).expect("render");

    let page = read(
        &entries,
        json!({"call_id": "c2", "head_lines": 3, "tail_lines": 2}),
    )
    .expect("preview page");
    let preview = page["events"][0]["text"].as_str().expect("preview text");
    assert!(!preview.contains("other output line"), "{preview}");
    let omitted = &page["omitted_ranges"][0];
    assert_eq!(omitted["entry_index"], 1);
    let start = omitted["start"].as_u64().expect("start") as usize;
    let end = omitted["end"].as_u64().expect("end") as usize;
    assert_eq!(
        preview,
        format!("{}{}", &projected[..start], &projected[end..])
    );

    let rest = read(
        &entries,
        json!({"entry_index": 1, "byte_offset": start, "call_id": "c2", "max_output_bytes": 307_200}),
    )
    .expect("continuation");
    assert_eq!(rest["text"], projected[start..]);
    assert_eq!(rest["total_bytes"], projected.len());
    assert_eq!(rest["truncated"], false);

    // A small budget pages through the same projected bytes.
    let slice = read(
        &entries,
        json!({"entry_index": 1, "byte_offset": start, "call_id": "c2", "max_output_bytes": 1024}),
    )
    .expect("small continuation");
    let text = slice["text"].as_str().expect("slice text");
    assert!(slice.to_string().len() <= 1024);
    assert_eq!(text, &projected[start..start + text.len()]);
    assert_eq!(slice["continuation"]["byte_offset"], start + text.len());

    let error = read(
        &entries,
        json!({"entry_index": 1, "byte_offset": 0, "call_id": "c9"}),
    )
    .expect_err("entry does not hold that call");
    assert!(error.contains("does not reference call_id"), "{error}");
}

#[test]
fn jaq_output_replaces_events() {
    let entries = build_round();
    let page = read(&entries, json!({"jaq": "map(.index)"})).expect("jaq page");
    assert_eq!(page["events"], json!([1, 2, 3, 4]));
    assert_eq!(page["truncated"], false);
    assert_eq!(page["scanned_through"], 4);

    let counted = read(&entries, json!({"jaq": "{count: length}"})).expect("jaq object");
    assert_eq!(counted["events"], json!({"count": 4}));
    let selected = read(
        &entries,
        json!({"jaq": "map(select(.type == \"tool_results\")) | length", "call_id": "c1"}),
    )
    .expect("jaq over a call_id page");
    assert_eq!(selected["events"], 1);
}

#[test]
fn jaq_output_over_the_budget_is_an_error() {
    let entries = build_round();
    let error = read(
        &entries,
        json!({"jaq": "[range(2000) | \"padding\"]", "max_output_bytes": 1024}),
    )
    .expect_err("expanded output must not pass the cap");
    assert!(error.contains("over max_output_bytes 1024"), "{error}");
}

#[test]
fn invalid_jaq_is_an_error() {
    let error = read(&build_round(), json!({"jaq": "this is (not valid jaq"}))
        .expect_err("invalid expression");
    assert!(error.contains("jaq"), "{error}");
}

#[test]
fn jaq_cannot_be_combined_with_a_continuation() {
    let error = HistoryRead::parse(json!({"entry_index": 1, "byte_offset": 0, "jaq": "."}))
        .expect_err("jaq with a continuation");
    assert!(error.contains("jaq cannot be combined"), "{error}");
}

#[test]
fn unknown_parameters_are_rejected() {
    for arguments in [
        json!({"type": "message"}),
        json!({"entry_type": "message", "limit": 5}),
        json!({"read": {"limit": 5}}),
    ] {
        let error = HistoryRead::parse(arguments.clone()).expect_err("unknown parameter");
        assert!(error.contains("unknown field"), "{arguments}: {error}");
    }
    let error = HistoryRead::parse(json!({"call_id": 7})).expect_err("non-string call_id");
    assert_eq!(error, "call_id must be a string");
    let error = HistoryRead::parse(json!(["message"])).expect_err("non-object arguments");
    assert_eq!(error, "arguments must be a JSON object");
}

#[test]
fn reader_validation_errors_are_reported() {
    let error = HistoryRead::parse(json!({"limit": 0})).expect_err("limit");
    // The parameters are flat here, so the message must not name `read.limit`.
    assert_eq!(error, "limit must be between 1 and 500");
    let error = HistoryRead::parse(json!({"max_output_bytes": 100})).expect_err("budget");
    assert!(
        error.contains("max_output_bytes must be between"),
        "{error}"
    );
    let error = HistoryRead::parse(json!({"text_regex": "("})).expect_err("regex");
    assert!(error.contains("text_regex"), "{error}");

    let missing = read(&build_round(), json!({"entry_index": 9, "byte_offset": 0}))
        .expect_err("entry not in the log");
    assert!(missing.contains("is not present"), "{missing}");
    assert!(!missing.contains("read."), "{missing}");
}

/// The loop guard hands the model these arguments in a pointer and in the
/// list of earlier results. They have to read back the one result they name,
/// out of a round that held others.
#[test]
fn the_guards_read_arguments_return_the_earlier_call_and_its_result() {
    let mut entries = build_round();
    // A later round the arguments must not pick up.
    entries.push(tool_calls(&[("c3", "fs_read")]));
    entries.push(tool_results(&[("c3", "fs_read", "another file")]));
    // A message records one less than its entry's log sequence: the round's
    // `tool_calls` entry is index 2 here, and the message says 1.
    let arguments = harnx_core::loop_guard::read_arguments(Some(1), Some("c2"));

    let page = read(&entries, arguments).expect("the pointer's arguments are valid");

    assert_eq!(indexes(&page), [2, 3]);
    let texts: Vec<&str> = page["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event["text"].as_str().unwrap())
        .collect();
    assert!(texts[0].contains("argument of c2"), "{}", texts[0]);
    assert!(
        texts[1].contains("contents of the makefile"),
        "{}",
        texts[1]
    );
    assert!(!texts.concat().contains("build ok"), "{texts:?}");
}

#[test]
fn null_arguments_read_as_omitted() {
    // A strict-mode model sends null for every parameter it leaves out.
    let entries = build_round();
    let page = read(
        &entries,
        json!({
            "call_id": null,
            "jaq": null,
            "types": null,
            "limit": null,
            "entry_index": null,
            "view": null,
            "grep": null,
            "context": null,
            "byte_limit": null,
            "byte_offset": null,
        }),
    )
    .expect("page");
    assert_eq!(indexes(&page), [1, 2, 3, 4]);
    assert_eq!(read(&entries, Value::Null).expect("no arguments"), page);
}
