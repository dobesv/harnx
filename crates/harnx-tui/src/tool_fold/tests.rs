use super::*;

fn call(id: &str, key: Option<&str>) -> TranscriptItem {
    TranscriptItem::ToolCall {
        tool_name: "pantheon_session_wait".to_string(),
        body: None,
        seq: None,
        timestamp: None,
        id: Some(id.to_string()),
        start_anchor: std::time::Instant::now(),
        final_elapsed_ms: None,
        rendered_cache: None,
        title: None,
        status: None,
        kind: None,
        locations: vec![],
        usage: None,
        coalesce_key: key.map(str::to_string),
    }
}

fn result(id: &str) -> TranscriptItem {
    TranscriptItem::ToolResultMarkdown {
        text: format!("result {id}"),
        full_detail: None,
        subagent_reply_owner: None,
        tool_call_id: Some(id.to_string()),
        rendered_cache: None,
    }
}

fn link(url: &str) -> TranscriptItem {
    TranscriptItem::MarkdownLink {
        text: url.to_string(),
        url: url.to_string(),
    }
}

fn text(body: &str) -> TranscriptItem {
    TranscriptItem::AssistantText {
        text: body.to_string(),
        seq: None,
        timestamp: None,
        rendered_cache: None,
    }
}

fn hidden(fold: &TranscriptFold, len: usize) -> Vec<usize> {
    (0..len).filter(|&i| fold.is_hidden(i)).collect()
}

#[test]
fn three_same_key_calls_fold_to_the_latest() {
    let items = vec![
        call("a", Some("k")),
        result("a"),
        call("b", Some("k")),
        result("b"),
        call("c", Some("k")),
        result("c"),
    ];
    let fold = TranscriptFold::compute(&items);
    assert_eq!(hidden(&fold, items.len()), vec![0, 1, 2, 3]);
    assert_eq!(fold.count_at(4), Some(3));
    assert_eq!(fold.count_at(0), None);
    let members = fold.members_at(4).unwrap();
    let ids: Vec<_> = members.iter().map(|m| m.call_id.as_str()).collect();
    assert_eq!(ids, ["a", "b", "c"]);
    assert_eq!(members[0].owned_indices, vec![1]);
    assert!(fold.is_navigable(&items, 4));
    assert!(!fold.is_navigable(&items, 0));
}

#[test]
fn single_call_does_not_fold() {
    let items = vec![call("a", Some("k")), result("a")];
    let fold = TranscriptFold::compute(&items);
    assert!(hidden(&fold, items.len()).is_empty());
    assert_eq!(fold.count_at(0), None);
}

#[test]
fn assistant_text_and_runtime_notes_split_runs() {
    let note = TranscriptItem::RuntimeNote {
        text: "note".into(),
        compact: "note".into(),
        seq: None,
        timestamp: None,
    };
    for splitter in [text("hello"), note] {
        let items = vec![call("a", Some("k")), splitter, call("b", Some("k"))];
        let fold = TranscriptFold::compute(&items);
        assert!(hidden(&fold, items.len()).is_empty(), "{items:?}");
    }
}

#[test]
fn reasoning_does_not_split_but_folds_into_the_run() {
    let items = vec![
        call("a", Some("k")),
        TranscriptItem::ThoughtText("thinking".into()),
        call("b", Some("k")),
    ];
    let fold = TranscriptFold::compute(&items);
    assert_eq!(fold.count_at(2), Some(2));
    assert!(fold.is_hidden(0));
}

#[test]
fn alternating_keys_and_unkeyed_calls_do_not_fold() {
    let items = vec![
        call("a", Some("x")),
        call("b", Some("y")),
        call("c", Some("x")),
        call("d", None),
        call("e", Some("x")),
    ];
    let fold = TranscriptFold::compute(&items);
    assert!(hidden(&fold, items.len()).is_empty());
}

#[test]
fn refusal_between_waits_splits() {
    // A blocked call has an ID but no key.
    let items = vec![call("a", Some("k")), call("r", None), call("b", Some("k"))];
    let fold = TranscriptFold::compute(&items);
    assert!(hidden(&fold, items.len()).is_empty());
}

#[test]
fn mixed_key_parallel_keeps_late_result_with_its_call() {
    // A(x), B(y), late result for A, then C(y): B and C fold, A's result
    // stays with A.
    let items = vec![
        call("a", Some("x")),
        call("b", Some("y")),
        result("a"),
        result("b"),
        call("c", Some("y")),
        result("c"),
    ];
    let fold = TranscriptFold::compute(&items);
    assert_eq!(hidden(&fold, items.len()), vec![1, 3]);
    assert_eq!(fold.count_at(4), Some(2));
    assert!(!fold.is_hidden(2), "A's result is A's, not part of the run");
}

#[test]
fn same_key_out_of_order_results_stay_with_their_calls() {
    let items = vec![
        call("a", Some("k")),
        call("b", Some("k")),
        result("b"),
        result("a"),
    ];
    let fold = TranscriptFold::compute(&items);
    assert_eq!(hidden(&fold, items.len()), vec![0, 3]);
    let members = fold.members_at(1).unwrap();
    assert_eq!(members[0].owned_indices, vec![3]);
    assert_eq!(members[1].owned_indices, vec![2]);
}

#[test]
fn links_follow_their_parent_row() {
    let items = vec![
        call("a", Some("k")),
        link("cid:a-call"),
        result("a"),
        link("cid:a-result"),
        call("b", Some("k")),
        result("b"),
        link("cid:b-result"),
    ];
    let fold = TranscriptFold::compute(&items);
    assert_eq!(hidden(&fold, items.len()), vec![0, 1, 2, 3]);
    assert_eq!(fold.count_at(4), Some(2));
}

#[test]
fn links_after_assistant_text_break_the_run() {
    let items = vec![
        call("a", Some("k")),
        text("see"),
        link("cid:x"),
        call("b", Some("k")),
    ];
    let fold = TranscriptFold::compute(&items);
    assert!(hidden(&fold, items.len()).is_empty());
}

#[test]
fn failures_and_unowned_rows() {
    let failure = TranscriptItem::ToolFailure {
        text: "tool failed: boom".into(),
        tool_call_id: Some("a".into()),
    };
    let unowned = TranscriptItem::ToolResultMarkdown {
        text: "orphan".into(),
        full_detail: None,
        subagent_reply_owner: None,
        tool_call_id: None,
        rendered_cache: None,
    };
    let items = vec![call("a", Some("k")), failure, call("b", Some("k"))];
    let fold = TranscriptFold::compute(&items);
    assert_eq!(hidden(&fold, items.len()), vec![0, 1]);

    let items = vec![call("a", Some("k")), unowned, call("b", Some("k"))];
    let fold = TranscriptFold::compute(&items);
    assert!(hidden(&fold, items.len()).is_empty());
}

#[test]
fn fold_marker_format() {
    assert_eq!(fold_marker(3), " ×3");
}

fn child_row(call_id: &str, session: &str) -> TranscriptItem {
    TranscriptItem::SubAgentSession {
        key: crate::types::MonitoredSessionKey {
            cluster: "local".into(),
            agent: "metis".into(),
            session_id: session.into(),
        },
        status: crate::types::SubAgentStatus::Completed,
        invocation_id: None,
        progress: None,
        tool_call_id: Some(call_id.into()),
    }
}

#[test]
fn sub_agent_rows_follow_their_call() {
    let items = vec![
        call("a", Some("k")),
        child_row("a", "child-a"),
        call("b", Some("k")),
        child_row("b", "child-b"),
    ];
    let fold = TranscriptFold::compute(&items);
    assert_eq!(hidden(&fold, items.len()), vec![0, 1]);
    assert!(
        fold.is_navigable(&items, 3),
        "latest child row stays navigable"
    );
}
