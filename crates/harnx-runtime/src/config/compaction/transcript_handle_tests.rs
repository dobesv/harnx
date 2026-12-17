//! `call_id` and `bytes` handles on the compaction transcript's tool elements.

use super::transcript::{render_transcript, Transcript};
use crate::session_history::body::tool_result_body;
use harnx_core::message::{Message, MessageContent, MessageContentToolCalls, MessageRole};
use harnx_core::session::ToolOutput;
use harnx_core::text::estimate_token_length;
use harnx_core::tool::{ToolCall, ToolResult};
use serde_json::{json, Value};

/// The `bytes` the transcript reports for a `tool()` fixture result.
pub(super) fn fixture_bytes(body: &str, failed: bool) -> usize {
    let output = json!({"_meta": {"harnx.dev/compaction": body}, "isError": failed});
    body_bytes(&output)
}

fn body_bytes(output: &Value) -> usize {
    tool_result_body(&ToolOutput {
        id: None,
        name: "any".into(),
        output: output.clone(),
        markdown: None,
        content: Vec::new(),
        user_surfaces: Vec::new(),
        switch_agent: None,
        coalesce_key: None,
    })
    .len()
}

/// A tool round whose single call has `id` and returns `output` as is.
fn round_with(id: Option<&str>, output: Value) -> Message {
    Message::new(
        MessageRole::Tool,
        MessageContent::ToolCalls(MessageContentToolCalls {
            text: String::new(),
            thought: None,
            sequence: false,
            rounds: Vec::new(),
            tool_results: vec![ToolResult::new(
                ToolCall::new("fetch".into(), json!({}), id.map(str::to_owned), None),
                output,
            )],
        }),
    )
}

fn msg(role: MessageRole, text: impl Into<String>) -> Message {
    Message::new(role, MessageContent::Text(text.into()))
}

fn fit(messages: &[Message], budget: usize) -> String {
    let result = Transcript::new(messages, 2000, None).fit(budget);
    assert!(
        estimate_token_length(&result) <= budget,
        "budget {budget}: {result}"
    );
    result
}

const CALL_ID: &str = "call_01HZX.a:b@c-d";

fn rendered_round(round: Message) -> String {
    render_transcript(&[round], 2000)
}

#[test]
fn typed_result_and_call_carry_the_call_id_and_body_size() {
    let output = json!({"content": [{"type": "text", "text": "héllo wörld"}], "isError": false});
    let rendered = rendered_round(round_with(Some(CALL_ID), output));
    let bytes = "héllo wörld".len();
    assert_eq!(bytes, 13, "the size counts UTF-8 bytes, not characters");
    let call = format!("<tool_call name=\"fetch\" call_id=\"{CALL_ID}\">");
    let result = format!(
        "<tool_result name=\"fetch\" status=\"completed\" call_id=\"{CALL_ID}\" bytes=\"{bytes}\">\nhéllo wörld\n</tool_result>"
    );
    assert!(rendered.contains(&call), "{rendered}");
    assert!(rendered.contains(&result), "{rendered}");
}

#[test]
fn stub_result_keeps_the_call_id_and_body_size() {
    let body = "large result ".repeat(200);
    let output = json!({"content": [{"type": "text", "text": body}]});
    let messages = [
        msg(MessageRole::User, "question"),
        round_with(Some(CALL_ID), output),
        msg(MessageRole::Assistant, "answer"),
    ];
    let rendered = fit(&messages, 60);
    let stub = format!(
        "<tool_result name=\"fetch\" status=\"completed\" call_id=\"{CALL_ID}\" bytes=\"{}\" output=\"omitted\"/>",
        body.len()
    );
    assert!(rendered.contains(&stub), "{rendered}");
}

#[test]
fn result_without_an_id_reports_its_size_but_no_call_id() {
    let output = json!({"content": [{"type": "text", "text": "abc"}]});
    let rendered = rendered_round(round_with(None, output));
    assert!(
        rendered.contains("<tool_result name=\"fetch\" status=\"completed\" bytes=\"3\">"),
        "{rendered}"
    );
    assert!(!rendered.contains("call_id"), "{rendered}");
}

/// A replayed log: a round whose results were written without ids (legacy),
/// then a round cut off before its results were persisted.
const REPLAYED_LOG: &str = r#"---
type: message
role: user
content: go
---
type: tool_calls
text: legacy round
calls:
  - name: fetch
    arguments: {}
    id: legacy-1
---
type: tool_results
results:
  - name: fetch
    output: legacy output
---
type: tool_calls
text: interrupted round
calls:
  - name: fetch
    arguments: {}
    id: orphan-1
---
type: message
role: user
content: next
"#;

#[test]
fn a_result_replay_made_up_gets_no_call_id_but_a_legacy_one_keeps_it() {
    let session = crate::config::session::load_from_log_for_test(REPLAYED_LOG);
    let rendered = render_transcript(&session.messages, 2000);
    // The legacy result is in the log, paired with its call by position;
    // the history tool's body view pairs it the same way.
    assert!(
        rendered.contains("<tool_result name=\"fetch\" status=\"completed\" call_id=\"legacy-1\""),
        "{rendered}"
    );
    // The interrupted call has no logged result: its placeholder can't be
    // read back, so only the call carries the id.
    assert!(
        rendered.contains("<tool_call name=\"fetch\" call_id=\"orphan-1\">"),
        "{rendered}"
    );
    assert_eq!(
        rendered.matches("call_id=\"orphan-1\"").count(),
        1,
        "{rendered}"
    );
    assert!(
        rendered.contains("<tool_result name=\"fetch\" status=\"completed\" bytes=\"91\">"),
        "{rendered}"
    );
}

#[test]
fn ids_outside_the_copyable_set_are_left_out() {
    let too_long = "a".repeat(201);
    let bad = [
        "",
        "has space",
        "quote\"id",
        "a/b",
        "new\nline",
        "<tag>",
        "ünï",
        &too_long,
    ];
    for id in bad {
        let output = json!({"content": [{"type": "text", "text": "abc"}]});
        let rendered = rendered_round(round_with(Some(id), output));
        assert!(!rendered.contains("call_id"), "id {id:?}: {rendered}");
        assert!(rendered.contains("bytes=\"3\""), "id {id:?}: {rendered}");
    }
    let longest = "a".repeat(200);
    let rendered = rendered_round(round_with(Some(&longest), json!({"content": []})));
    assert_eq!(
        rendered.matches(&format!("call_id=\"{longest}\"")).count(),
        2,
        "{rendered}"
    );
}

#[test]
fn generic_tool_role_messages_get_no_handles() {
    let message = msg(MessageRole::Tool, "plain result");
    let rendered = render_transcript(std::slice::from_ref(&message), 2000);
    assert!(
        rendered.contains("<tool_result>\nplain result\n</tool_result>"),
        "{rendered}"
    );
    assert!(!rendered.contains("call_id") && !rendered.contains("bytes"));
    let kept = Transcript::new(&[] as &[Message], 2000, None)
        .with_kept(&[message])
        .fit(usize::MAX);
    assert!(kept.contains("<tool_result/>"), "{kept}");
    assert!(!kept.contains("call_id") && !kept.contains("bytes"));
}

#[test]
fn kept_tool_calls_carry_the_call_id_when_usable() {
    let with_id = round_with(Some(CALL_ID), json!({"content": []}));
    let without_id = round_with(None, json!({"content": []}));
    let bad_id = round_with(Some("not usable"), json!({"content": []}));
    let rendered = Transcript::new(&[] as &[Message], 2000, None)
        .with_kept(&[with_id, without_id, bad_id])
        .fit(usize::MAX);
    let (_, kept) = rendered.split_once("</transcript>\n\n").unwrap();
    assert_eq!(
        kept,
        format!(
            "<kept_after_summary>\n\
             <tool_call name=\"fetch\" call_id=\"{CALL_ID}\"/>\n\n\
             <tool_call name=\"fetch\"/>\n\n\
             <tool_call name=\"fetch\"/>\n\
             </kept_after_summary>"
        )
    );
}

#[test]
fn bytes_equal_the_history_tool_body_length() {
    let cases = [
        json!({"content": [{"type": "text", "text": "line one\nline two ✓"}]}),
        json!({
            "content": [{"type": "text", "text": "summary"}],
            "structuredContent": {"rows": [1, 2, 3]}
        }),
        json!({"content": [], "structuredContent": {"city": "Zürich", "temps": [1, 2]}}),
        json!("a bare string"),
        json!({"plain": "json"}),
    ];
    for output in cases {
        let expected = body_bytes(&output);
        assert!(expected > 0, "{output}");
        let rendered = rendered_round(round_with(Some(CALL_ID), output.clone()));
        assert!(
            rendered.contains(&format!("bytes=\"{expected}\"")),
            "{output}: {rendered}"
        );
    }
    // A structuredContent-only result is sized by its pretty-printed JSON.
    let structured = json!({"content": [], "structuredContent": {"city": "Zürich"}});
    assert_eq!(
        body_bytes(&structured),
        "{\n  \"city\": \"Zürich\"\n}".len()
    );
}
