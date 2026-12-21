use super::*;
use serde_json::json;

fn wait_rule() -> CoalesceRule {
    CoalesceRule::new(["session_id", "prompt_id"])
}

fn key(rule: Option<&CoalesceRule>, tool: &str, args: Value) -> Option<String> {
    coalesce_key(rule, tool, &args)
}

// ---- coalesce_key -------------------------------------------------------

#[test]
fn key_is_none_without_a_rule() {
    assert_eq!(
        key(
            None,
            "session_wait",
            json!({"session_id": "a", "prompt_id": "p"})
        ),
        None
    );
}

#[test]
fn key_is_none_when_a_listed_argument_is_absent_or_null() {
    let rule = wait_rule();
    let tool = "session_wait";
    assert_eq!(key(Some(&rule), tool, json!({"session_id": "a"})), None);
    assert_eq!(
        key(
            Some(&rule),
            tool,
            json!({"session_id": "a", "prompt_id": null})
        ),
        None
    );
    assert_eq!(key(Some(&rule), tool, json!({})), None);
    // Arguments that aren't an object can't supply any listed argument.
    assert_eq!(key(Some(&rule), tool, json!("a")), None);
    assert_eq!(key(Some(&rule), tool, Value::Null), None);
}

#[test]
fn key_is_stable_for_equal_arguments_and_ignores_unlisted_ones() {
    let rule = wait_rule();
    let base = key(
        Some(&rule),
        "session_wait",
        json!({"session_id": "a", "prompt_id": "p"}),
    )
    .expect("key");
    let again = key(
        Some(&rule),
        "session_wait",
        json!({"prompt_id": "p", "session_id": "a", "seconds": 240}),
    );
    assert_eq!(again.as_deref(), Some(base.as_str()));
    let other = key(
        Some(&rule),
        "session_wait",
        json!({"session_id": "a", "prompt_id": "q"}),
    );
    assert_ne!(other.as_deref(), Some(base.as_str()));
}

#[test]
fn key_is_the_same_for_differently_ordered_object_arguments() {
    let rule = CoalesceRule::new(["filter"]);
    let a: Value = serde_json::from_str(r#"{"filter": {"a": 1, "b": {"x": 1, "y": [1, 2]}}}"#)
        .expect("json a");
    let b: Value = serde_json::from_str(r#"{"filter": {"b": {"y": [1, 2], "x": 1}, "a": 1}}"#)
        .expect("json b");
    assert_eq!(
        coalesce_key(Some(&rule), "t", &a),
        coalesce_key(Some(&rule), "t", &b)
    );
    assert!(coalesce_key(Some(&rule), "t", &a).is_some());
    // Array order is meaningful.
    let c = json!({"filter": {"a": 1, "b": {"x": 1, "y": [2, 1]}}});
    assert_ne!(
        coalesce_key(Some(&rule), "t", &a),
        coalesce_key(Some(&rule), "t", &c)
    );
}

#[test]
fn key_distinguishes_argument_order_and_value_types() {
    let rule = CoalesceRule::new(["a", "b"]);
    let ab = key(Some(&rule), "t", json!({"a": "x", "b": "y"}));
    let ba = key(Some(&rule), "t", json!({"a": "y", "b": "x"}));
    assert_ne!(ab, ba);
    let rule = CoalesceRule::new(["a"]);
    assert_ne!(
        key(Some(&rule), "t", json!({"a": 1})),
        key(Some(&rule), "t", json!({"a": "1"}))
    );
    // Falsy but present values still key.
    assert!(key(Some(&rule), "t", json!({"a": ""})).is_some());
    assert!(key(Some(&rule), "t", json!({"a": false})).is_some());
}

#[test]
fn key_has_a_fixed_length_whatever_the_argument_size() {
    let rule = CoalesceRule::new(["blob"]);
    let small = key(Some(&rule), "t", json!({"blob": "x"})).expect("small");
    let large = key(Some(&rule), "t", json!({"blob": "x".repeat(1_000_000)})).expect("large");
    assert_eq!(small.len(), 32);
    assert_eq!(large.len(), 32);
    assert!(large.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_ne!(small, large);
}

#[test]
fn key_pins_the_digest_so_it_stays_stable_across_builds() {
    // Persisted keys are compared across sessions, so a change here breaks
    // folding of recorded sessions. Update only with a migration plan.
    let rule = wait_rule();
    assert_eq!(
        key(
            Some(&rule),
            "session_wait",
            json!({"session_id": "a", "prompt_id": "p"})
        )
        .as_deref(),
        Some("544544de453c3ccde153c52fee25230c")
    );
}

#[test]
fn tool_names_separate_keys_unless_a_group_matches() {
    let rule = CoalesceRule::new(["execution_id"]);
    let args = json!({"execution_id": "e1"});
    assert_ne!(
        key(Some(&rule), "bash_status", args.clone()),
        key(Some(&rule), "bash_wait", args.clone())
    );
    assert_ne!(
        key(Some(&rule), "metis_session_wait", args.clone()),
        key(Some(&rule), "oracle_session_wait", args.clone())
    );

    let grouped = rule.clone().with_group("bash-poll");
    assert_eq!(
        key(Some(&grouped), "bash_status", args.clone()),
        key(Some(&grouped), "bash_wait", args.clone())
    );
    // A group replaces the tool name rather than adding to it.
    assert_ne!(
        key(Some(&grouped), "bash_wait", args.clone()),
        key(Some(&rule), "bash_wait", args.clone())
    );
    // A group named like a tool collides with that tool's own key by design.
    let named = rule.clone().with_group("bash_wait");
    assert_eq!(
        key(Some(&named), "other", args.clone()),
        key(Some(&rule), "bash_wait", args)
    );
}

#[test]
fn empty_key_args_fold_every_call_of_the_tool() {
    let rule = CoalesceRule::new(Vec::<String>::new());
    let first = key(Some(&rule), "history_read", json!({"limit": 5}));
    assert!(first.is_some());
    assert_eq!(first, key(Some(&rule), "history_read", json!({"limit": 9})));
    assert_eq!(first, key(Some(&rule), "history_read", Value::Null));
    assert_ne!(first, key(Some(&rule), "other_tool", json!({})));
}

// ---- fold_runs ----------------------------------------------------------

fn call(id: &str, key: &str) -> RowClass {
    RowClass::ToolCall {
        call_id: id.to_string(),
        key: Some(key.to_string()),
    }
}

fn unkeyed(id: &str) -> RowClass {
    RowClass::ToolCall {
        call_id: id.to_string(),
        key: None,
    }
}

fn owned(id: &str) -> RowClass {
    RowClass::Owned {
        call_id: id.to_string(),
    }
}

fn runs_of(rows: &[RowClass]) -> Vec<(Vec<String>, Vec<usize>)> {
    fold_runs(rows)
        .into_iter()
        .map(|run| {
            let ids = run.members.iter().map(|m| m.call_id.clone()).collect();
            (ids, run.item_indices())
        })
        .collect()
}

#[test]
fn three_consecutive_waits_fold_into_one_run() {
    let rows = [call("c1", "x"), call("c2", "x"), call("c3", "x")];
    let runs = fold_runs(&rows);
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].key, "x");
    assert_eq!(runs[0].call_ids(), ["c1", "c2", "c3"]);
    assert_eq!(runs[0].latest().call_id, "c3");
    assert_eq!(runs[0].latest().call_index, 2);
    assert_eq!(runs[0].item_indices(), [0, 1, 2]);
}

#[test]
fn owned_rows_between_calls_neither_split_nor_join_runs() {
    // call, its result, call, its result, call (still running).
    let rows = [
        call("c1", "x"),
        owned("c1"),
        call("c2", "x"),
        owned("c2"),
        call("c3", "x"),
    ];
    let runs = fold_runs(&rows);
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].call_ids(), ["c1", "c2", "c3"]);
    assert_eq!(runs[0].members[0].owned_indices, [1]);
    assert_eq!(runs[0].members[1].owned_indices, [3]);
    assert!(runs[0].members[2].owned_indices.is_empty());
    assert_eq!(runs[0].item_indices(), [0, 1, 2, 3, 4]);
}

#[test]
fn assistant_text_splits_a_run() {
    let rows = [call("c1", "x"), RowClass::Break, call("c2", "x")];
    let runs = fold_runs(&rows);
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].call_ids(), ["c1"]);
    assert_eq!(runs[1].call_ids(), ["c2"]);
}

#[test]
fn a_runtime_note_splits_a_run() {
    // Notes are visible rows, so they classify as Break like assistant text.
    let rows = [
        call("c1", "x"),
        owned("c1"),
        RowClass::Break,
        call("c2", "x"),
        owned("c2"),
    ];
    let runs = fold_runs(&rows);
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].item_indices(), [0, 1]);
    assert_eq!(runs[1].item_indices(), [3, 4]);
}

#[test]
fn alternating_keys_make_separate_runs() {
    let rows = [call("c1", "a"), call("c2", "b"), call("c3", "a")];
    let runs = fold_runs(&rows);
    assert_eq!(runs.len(), 3);
    for (run, id) in runs.iter().zip(["c1", "c2", "c3"]) {
        assert_eq!(run.call_ids(), [id]);
    }
}

#[test]
fn reasoning_between_calls_does_not_split() {
    let rows = [call("c1", "x"), RowClass::Neutral, call("c2", "x")];
    let runs = fold_runs(&rows);
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].call_ids(), ["c1", "c2"]);
    // The neutral row isn't part of the run's items.
    assert_eq!(runs[0].item_indices(), [0, 2]);
}

#[test]
fn different_tool_same_target_does_not_fold() {
    // bash_status X, bash_wait X differ in key because the tool name does.
    let rule = CoalesceRule::new(["execution_id"]);
    let args = json!({"execution_id": "X"});
    let rows = [
        RowClass::ToolCall {
            call_id: "s".into(),
            key: coalesce_key(Some(&rule), "bash_status", &args),
        },
        RowClass::ToolCall {
            call_id: "w".into(),
            key: coalesce_key(Some(&rule), "bash_wait", &args),
        },
    ];
    assert_eq!(fold_runs(&rows).len(), 2);
}

#[test]
fn mixed_key_parallel_round_with_a_late_result_folds_b_and_c() {
    // Round: A(x), B(y); B starts before A's result arrives; then C(y).
    let rows = [
        call("A", "x"),
        call("B", "y"),
        owned("A"),
        call("C", "y"),
        owned("B"),
        owned("C"),
    ];
    let runs = fold_runs(&rows);
    assert_eq!(runs.len(), 2);

    assert_eq!(runs[0].key, "x");
    assert_eq!(runs[0].call_ids(), ["A"]);
    assert_eq!(runs[0].members[0].owned_indices, [2]);
    assert_eq!(runs[0].item_indices(), [0, 2]);

    assert_eq!(runs[1].key, "y");
    assert_eq!(runs[1].call_ids(), ["B", "C"]);
    assert_eq!(runs[1].members[0].owned_indices, [4]);
    assert_eq!(runs[1].members[1].owned_indices, [5]);
    assert_eq!(runs[1].latest().call_id, "C");
    assert_eq!(runs[1].item_indices(), [1, 3, 4, 5]);
}

#[test]
fn history_order_of_the_mixed_key_example_folds_the_same() {
    // Reload order puts each result right after the round's calls.
    let rows = [
        call("A", "x"),
        call("B", "y"),
        owned("B"),
        owned("A"),
        call("C", "y"),
        owned("C"),
    ];
    let runs = fold_runs(&rows);
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].call_ids(), ["A"]);
    assert_eq!(runs[0].members[0].owned_indices, [3]);
    assert_eq!(runs[1].call_ids(), ["B", "C"]);
    assert_eq!(runs[1].members[0].owned_indices, [2]);
    assert_eq!(runs[1].members[1].owned_indices, [5]);
}

#[test]
fn same_key_parallel_calls_with_out_of_order_results_keep_their_own_results() {
    let rows = [
        call("A", "x"),
        call("B", "x"),
        call("C", "x"),
        owned("C"),
        owned("A"),
        owned("B"),
    ];
    let runs = fold_runs(&rows);
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].call_ids(), ["A", "B", "C"]);
    assert_eq!(runs[0].members[0].owned_indices, [4]);
    assert_eq!(runs[0].members[1].owned_indices, [5]);
    assert_eq!(runs[0].members[2].owned_indices, [3]);
    assert_eq!(runs[0].latest().call_id, "C");
}

#[test]
fn an_owned_row_listed_before_its_call_still_binds_to_it() {
    let rows = [owned("B"), call("A", "x"), call("B", "x")];
    let runs = fold_runs(&rows);
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].call_ids(), ["A", "B"]);
    assert_eq!(runs[0].members[1].owned_indices, [0]);
    assert_eq!(runs[0].item_indices(), [0, 1, 2]);
}

#[test]
fn an_owned_row_of_an_unkeyed_call_binds_to_it_and_does_not_split() {
    // The unkeyed call itself splits; its result row is just owned.
    let rows = [call("c1", "x"), unkeyed("u"), owned("u"), call("c2", "x")];
    let runs = fold_runs(&rows);
    assert_eq!(runs.len(), 2, "the unkeyed call is a boundary");

    // Same, but the unkeyed call's result sits between two keyed calls that
    // are otherwise adjacent: no boundary comes from the owned row itself.
    let rows = [call("c1", "x"), owned("u"), call("c2", "x"), unkeyed("u")];
    let runs = fold_runs(&rows);
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].call_ids(), ["c1", "c2"]);
}

#[test]
fn an_unkeyed_call_between_two_waits_splits_them() {
    let rows = [call("c1", "x"), unkeyed("r"), owned("r"), call("c2", "x")];
    assert_eq!(
        runs_of(&rows),
        [
            (vec!["c1".to_string()], vec![0]),
            (vec!["c2".to_string()], vec![3])
        ]
    );
}

#[test]
fn an_orphan_owned_row_is_an_unkeyed_call_boundary() {
    // A refusal's result without a call row in the view.
    let rows = [call("c1", "x"), owned("refused"), call("c2", "x")];
    let runs = fold_runs(&rows);
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].call_ids(), ["c1"]);
    assert_eq!(runs[1].call_ids(), ["c2"]);
    assert!(runs
        .iter()
        .all(|run| run.item_indices().iter().all(|&i| i != 1)));
}

#[test]
fn a_duplicate_call_id_is_an_unkeyed_boundary() {
    let rows = [call("c1", "x"), call("c1", "x"), call("c2", "x")];
    let runs = fold_runs(&rows);
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].call_ids(), ["c1"]);
    assert_eq!(runs[1].call_ids(), ["c2"]);
}

#[test]
fn a_run_of_one_and_empty_input() {
    assert!(fold_runs(&[]).is_empty());
    let rows = [
        RowClass::Break,
        call("c1", "x"),
        owned("c1"),
        RowClass::Break,
    ];
    let runs = fold_runs(&rows);
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].members.len(), 1);
    assert_eq!(runs[0].item_indices(), [1, 2]);
    assert!(fold_runs(&[unkeyed("a"), RowClass::Neutral, owned("a")]).is_empty());
}

/// A blank key only comes from malformed wire data. It breaks a run like an
/// unkeyed call instead of folding blank-keyed calls together.
#[test]
fn blank_keys_never_fold() {
    let rows = [
        call("c1", ""),
        call("c2", ""),
        call("c3", "x"),
        call("c4", "x"),
    ];
    assert_eq!(
        runs_of(&rows),
        [(vec!["c3".to_string(), "c4".to_string()], vec![2, 3])]
    );
}
