// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use harnx_core::api_types::CompletionTokenUsage;
use harnx_core::event::{SubAgentProgress, SubAgentProgressStatus};
use harnx_core::session::ToolOutput;
use harnx_core::tool::ToolCall;
use serde_json::{json, Value};

use SubAgentProgressStatus::{Cancelled, Cancelling, Done, Failed, Running, Unconfirmed};

fn call(id: &str, name: &str, arguments: Value) -> ToolCall {
    ToolCall::new(name.to_owned(), arguments, Some(id.to_owned()), None)
}

fn anonymous(name: &str, arguments: Value) -> ToolCall {
    ToolCall::new(name.to_owned(), arguments, None, None)
}

fn result(id: Option<&str>, name: &str, output: Value) -> ToolOutput {
    ToolOutput {
        id: id.map(str::to_owned),
        name: name.to_owned(),
        output,
        markdown: None,
        content: Vec::new(),
        user_surfaces: Vec::new(),
        switch_agent: None,
        coalesce_key: None,
    }
}

fn ok(id: &str) -> ToolOutput {
    result(Some(id), "tool", json!({}))
}

fn failed(id: &str) -> ToolOutput {
    result(Some(id), "tool", json!({"isError": true}))
}

fn no_link(_: &str, _: &str) -> Option<String> {
    None
}

fn progress(invocation: &str, status: SubAgentProgressStatus) -> SubAgentProgress {
    SubAgentProgress {
        invocation_id: invocation.to_owned(),
        agent: "coder".to_owned(),
        session_id: "s2".to_owned(),
        status,
        elapsed_ms: 65_000,
        usage: CompletionTokenUsage::default(),
        tool_call_count: 3,
        title: Some("Fix the bug".to_owned()),
        tool_call_id: None,
        pending_interaction: None,
    }
}

fn saved_and_read(rows: &Rows) -> Rows {
    serde_json::from_slice(&serde_json::to_vec(rows).unwrap()).unwrap()
}

/// One call that runs.
fn running(name: &str, arguments: Value) -> Rows {
    let mut rows = Rows::default();
    rows.call(&[call("a", name, arguments)]);
    rows
}

#[test]
fn back_to_back_calls_share_a_row_until_the_agent_writes() {
    let mut rows = Rows::default();
    rows.call(&[call("a", "bash_exec", json!({"command": "ls"}))]);
    rows.started("a", Some("ls"));
    rows.settle(&[ok("a")], &no_link);
    rows.call(&[call("b", "fs_grep", json!({"pattern": "x", "path": "src"}))]);
    rows.settle(&[ok("b")], &no_link);
    rows.close_group();
    rows.call(&[call("c", "bash_exec", json!({"command": "pwd"}))]);

    let all = rows.all();
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].id, "tool:1");
    assert_eq!(all[0].title, "Running a command, Searching files");
    assert_eq!(all[0].status, RowStatus::Done);
    assert_eq!(all[0].details, "ls\nfs\\_grep\\: path\\: src; pattern\\: x");
    assert_eq!(all[1].id, "tool:2");
    assert_eq!(all[1].status, RowStatus::Running);
}

#[test]
fn a_group_runs_while_it_may_get_more_calls() {
    let mut rows = running("bash_exec", json!({}));
    rows.settle(&[ok("a")], &no_link);
    assert_eq!(rows.all()[0].status, RowStatus::Running);
    rows.close_group();
    assert_eq!(rows.all()[0].status, RowStatus::Done);
}

#[test]
fn a_closed_group_runs_until_its_calls_are_settled() {
    let mut rows = running("bash_exec", json!({}));
    rows.close_group();
    assert_eq!(rows.all()[0].status, RowStatus::Running);
    rows.settle(&[ok("a")], &no_link);
    assert_eq!(rows.all()[0].status, RowStatus::Done);
}

#[test]
fn a_failed_call_fails_its_group_and_is_named_again() {
    let mut rows = running("bash_exec", json!({"command": "false"}));
    rows.call(&[call("b", "fs_ls", json!({}))]);
    rows.started("a", Some("false"));
    rows.settle(&[failed("a"), ok("b")], &no_link);
    rows.close_group();
    assert_eq!(rows.all()[0].status, RowStatus::Failed);
    assert_eq!(rows.all()[0].details, "false\nFailed\\: false");
}

#[test]
fn any_of_three_flags_marks_a_failed_call() {
    for flag in ["is_error", "isError", "blocked_by_hook"] {
        for (value, status) in [
            (json!(true), RowStatus::Failed),
            (json!(false), RowStatus::Done),
            (json!("true"), RowStatus::Done),
        ] {
            let mut rows = running("bash_exec", json!({}));
            let output = result(Some("a"), "bash_exec", json!({ (flag): value }));
            rows.settle(&[output], &no_link);
            rows.close_group();
            assert_eq!(rows.all()[0].status, status, "{flag}: {value}");
        }
    }
}

#[test]
fn a_call_without_a_summary_lists_its_arguments_in_sorted_order() {
    let arguments = json!({"b": {"z": 1, "a": [true]}, "a": "two\nlines"});
    let mut rows = running("look", arguments);
    rows.started("a", None);
    assert_eq!(
        rows.all()[0].details,
        r#"look\: a\: two lines; b\: \{"a"\:\[true\],"z"\:1\}"#
    );
}

#[test]
fn a_blank_summary_counts_as_none() {
    let mut rows = running("look", json!({"at": "it"}));
    rows.started("a", Some(" \n "));
    assert_eq!(rows.all()[0].details, "look\\: at\\: it");
}

#[test]
fn arguments_that_are_no_object_are_shown_whole() {
    let rows_with = |arguments: Value| {
        let mut rows = running("look", arguments);
        rows.started("a", None);
        rows.all()[0].details.clone()
    };
    assert_eq!(rows_with(json!("at it")), "look\\: at it");
    assert_eq!(rows_with(json!([1, 2])), "look\\: \\[1,2\\]");
    assert_eq!(rows_with(json!("")), "");
    assert_eq!(rows_with(Value::Null), "");
}

#[test]
fn a_call_without_arguments_or_summary_is_named_only_if_it_fails() {
    let mut rows = running("look", json!({}));
    rows.started("a", None);
    assert_eq!(rows.all()[0].details, "");
    rows.settle(&[failed("a")], &no_link);
    assert_eq!(rows.all()[0].details, "Failed\\: look");
}

#[test]
fn a_call_is_listed_when_it_starts_or_else_when_it_settles() {
    let mut rows = running("bash_exec", json!({"command": "one"}));
    rows.call(&[call("b", "bash_exec", json!({"command": "two"}))]);
    assert_eq!(rows.all()[0].details, "");
    rows.started("b", Some("two"));
    rows.started("b", Some("two"));
    assert_eq!(rows.all()[0].details, "two");
    rows.settle(&[ok("a"), ok("b")], &no_link);
    assert_eq!(rows.all()[0].details, "two\nbash\\_exec\\: command\\: one");
}

#[test]
fn the_title_counts_calls_by_their_friendly_names() {
    let mut rows = Rows::default();
    let names = [
        "fs_edit",
        "look",
        "fs_insert",
        "fs_re_replace",
        "look",
        "fs_read",
    ];
    for (n, name) in names.iter().enumerate() {
        rows.call(&[call(&n.to_string(), name, json!({}))]);
    }
    assert_eq!(
        rows.all()[0].title,
        "Editing a file ×3, look ×2, Reading a file"
    );
}

#[test]
fn a_sub_agent_that_runs_has_no_details() {
    let mut rows = Rows::default();
    rows.child(&progress("i1", Running), Some("https://h/s2".to_owned()));
    rows.child(&progress("i1", Cancelling), None);
    rows.child(&progress("i1", Unconfirmed), None);
    let expected = WantedRow {
        id: "agent:i1".to_owned(),
        title: "coder".to_owned(),
        status: RowStatus::Running,
        details: String::new(),
        link: Some("https://h/s2".to_owned()),
    };
    assert_eq!(rows.all(), [expected]);
}

#[test]
fn a_sub_agent_that_ended_says_how() {
    for (status, row_status, word) in [
        (Done, RowStatus::Done, "done"),
        (Failed, RowStatus::Failed, "failed"),
        (Cancelled, RowStatus::Failed, "cancelled"),
    ] {
        let mut rows = Rows::default();
        rows.child(&progress("i1", status), None);
        let row = &rows.all()[0];
        assert_eq!(row.status, row_status);
        assert_eq!(row.details, format!("{word} · 1m 5s · 3 tool calls"));
    }
}

#[test]
fn a_time_of_zero_is_left_out() {
    let cases = [
        (999, 0, "done · 0 tool calls"),
        (5_000, 1, "done · 5s · 1 tool call"),
        (3_600_000, 2, "done · 1h 0m 0s · 2 tool calls"),
    ];
    for (elapsed_ms, tool_call_count, details) in cases {
        let mut rows = Rows::default();
        let progress = SubAgentProgress {
            elapsed_ms,
            tool_call_count,
            ..progress("i1", Done)
        };
        rows.child(&progress, None);
        assert_eq!(rows.all()[0].details, details);
    }
}

#[test]
fn a_settled_sub_agent_ignores_later_progress() {
    for (first, later) in [
        (Done, Running),
        (Done, Failed),
        (Cancelled, Running),
        (Failed, Running),
        (Failed, Failed),
    ] {
        let mut rows = Rows::default();
        rows.child(&progress("i1", first), None);
        let before = rows.all();
        rows.child(&progress("i1", later), None);
        assert_eq!(rows.all(), before, "{first:?} then {later:?}");
    }
}

#[test]
fn done_and_cancelled_correct_a_failed_sub_agent() {
    for (later, status, word) in [
        (Done, RowStatus::Done, "done"),
        (Cancelled, RowStatus::Failed, "cancelled"),
    ] {
        for forgotten in [false, true] {
            let mut rows = Rows::default();
            rows.child(&progress("i1", Failed), None);
            if forgotten {
                rows.forget(|_| true);
                assert!(rows.is_empty());
            }
            let mut rows = saved_and_read(&rows);
            rows.child(&progress("i1", later), None);
            let row = &rows.all()[0];
            assert_eq!(row.status, status);
            assert_eq!(
                row.details,
                format!("failed · 1m 5s · 3 tool calls\n{word} · 1m 5s · 3 tool calls")
            );
            // Corrected only once.
            let corrected = rows.all();
            rows.child(&progress("i1", Done), None);
            assert_eq!(rows.all(), corrected);
        }
    }
}

#[test]
fn a_forgotten_sub_agent_is_not_opened_again() {
    let mut rows = Rows::default();
    rows.child(&progress("i1", Done), None);
    rows.forget(|_| true);
    let mut rows = saved_and_read(&rows);
    rows.child(&progress("i1", Running), None);
    rows.child(&progress("i1", Failed), None);
    assert!(rows.is_empty());
}

#[test]
fn a_turn_that_ends_stops_its_calls() {
    let mut rows = running("bash_exec", json!({}));
    rows.close_group();
    rows.call(&[call("b", "fs_ls", json!({}))]);
    rows.settle(&[ok("b")], &no_link);
    rows.call(&[call("c", "fs_ls", json!({}))]);
    rows.end_turn();
    let all = rows.all();
    assert_eq!(all[0].title, "Running a command (stopped)");
    assert_eq!(all[0].status, RowStatus::Failed);
    assert_eq!(all[1].title, "Listing a directory ×2 (stopped)");
    assert_eq!(all[1].status, RowStatus::Failed);
    rows.settle(&[ok("a"), ok("c")], &no_link);
    assert_eq!(rows.all(), all);
}

#[test]
fn a_turn_that_ends_closes_its_group() {
    let mut rows = running("bash_exec", json!({}));
    rows.settle(&[ok("a")], &no_link);
    rows.end_turn();
    assert_eq!(rows.all()[0].title, "Running a command");
    assert_eq!(rows.all()[0].status, RowStatus::Done);
}

#[test]
fn a_turn_that_ends_leaves_a_sub_agent_running() {
    let mut rows = Rows::default();
    rows.child(&progress("i1", Running), None);
    rows.end_turn();
    let all = rows.all();
    assert_eq!(all[0].title, "coder (still running)");
    assert_eq!(all[0].status, RowStatus::Done);
    rows.child(&progress("i1", Done), None);
    assert_eq!(rows.all(), all);
    rows.forget(|_| true);
    rows.child(&progress("i1", Running), None);
    assert!(rows.is_empty());
}

#[test]
fn the_next_turn_starts_over() {
    let mut rows = running("bash_exec", json!({}));
    rows.child(&progress("i1", Running), None);
    rows.end_turn();
    rows.forget(|_| true);
    rows.leave_message();
    assert_eq!((rows.groups, rows.ended.len()), (0, 0));
    rows.child(&progress("i1", Done), None);
    assert!(rows.is_empty(), "a late report");
    rows.call(&[call("a", "bash_exec", json!({}))]);
    rows.child(&progress("i1", Running), None);
    let ids: Vec<String> = rows.all().into_iter().map(|row| row.id).collect();
    assert_eq!(ids, ["tool:1", "agent:i1"]);
}

/// The message then goes on with the next turn, or with the same one.
#[test]
fn a_message_that_goes_on_keeps_what_its_rows_are_from() {
    for ends_turn in [true, false] {
        let mut rows = running("bash_exec", json!({}));
        rows.settle(&[ok("a")], &no_link);
        rows.child(&progress("i1", Failed), None);
        if ends_turn {
            rows.end_turn();
        } else {
            // A message may end within a turn.
            rows.leave_message();
        }
        rows.forget(|_| true);
        let mut rows = saved_and_read(&rows);
        rows.call(&[call("a", "bash_exec", json!({}))]);
        assert_eq!(rows.all()[0].id, "tool:2");
        rows.child(&progress("i1", Done), None);
        assert!(rows.all()[1].details.starts_with("failed · "));
    }
}

/// Or a session whose rows Slack never takes would remember every sub-agent.
#[test]
fn rows_that_wait_keep_only_their_own_sub_agents() {
    let mut rows = Rows::default();
    rows.child(&progress("i1", Failed), None);
    rows.child(&progress("i2", Failed), None);
    rows.end_turn();
    rows.forget(|row| row.id == "agent:i1");
    rows.leave_message();
    let ended: Vec<_> = rows.ended.keys().collect();
    assert_eq!(ended, ["i2"]);
}

#[test]
fn groups_never_share_an_id() {
    let mut rows = running("bash_exec", json!({}));
    rows.settle(&[ok("a")], &no_link);
    rows.close_group();
    rows.forget(|_| true);
    let mut rows = saved_and_read(&rows);
    rows.call(&[call("a", "bash_exec", json!({}))]);
    assert_eq!(rows.all()[0].id, "tool:2");
    // Nor with a row of the last turn that Slack doesn't show yet.
    rows.end_turn();
    rows.call(&[call("a", "bash_exec", json!({}))]);
    assert_eq!(rows.all()[1].id, "tool:3");
}

#[test]
fn a_reused_call_id_means_the_call_that_runs() {
    let mut rows = running("bash_exec", json!({"command": "one"}));
    rows.settle(&[ok("a")], &no_link);
    rows.close_group();
    rows.call(&[call("a", "bash_exec", json!({"command": "two"}))]);
    rows.started("a", Some("two"));
    rows.settle(&[failed("a")], &no_link);
    let all = rows.all();
    assert_eq!(all[0].status, RowStatus::Done);
    assert_eq!(all[1].details, "two\nFailed\\: two");
}

#[test]
fn a_result_without_an_id_settles_a_call_of_its_tool_without_one() {
    let mut rows = running("look", json!({"n": 1}));
    rows.call(&[
        anonymous("other", json!({"n": 2})),
        anonymous("look", json!({"n": 3})),
        anonymous("look", json!({"n": 4})),
    ]);
    rows.settle(&[result(None, "look", json!({}))], &no_link);
    assert_eq!(rows.all()[0].details, "look\\: n\\: 3");
}

#[test]
fn unknown_calls_change_nothing() {
    let mut rows = running("bash_exec", json!({"command": "ls"}));
    let before = rows.clone();
    rows.started("b", Some("pwd"));
    let mut output = failed("b");
    output.output["sub_agent_progress"] = json!(progress("i1", Done));
    rows.settle(&[output, result(None, "bash_exec", json!({}))], &no_link);
    assert_eq!(rows, before);
}

#[test]
fn a_result_reports_its_sub_agent() {
    let mut rows = running("agent", json!({}));
    let output = result(
        Some("a"),
        "agent",
        json!({"sub_agent_progress": progress("i1", Done)}),
    );
    let link = |agent: &str, session: &str| Some(format!("https://h/{agent}/{session}"));
    rows.settle(std::slice::from_ref(&output), &link);
    let child = &rows.all()[1];
    assert_eq!(child.id, "agent:i1");
    assert_eq!(child.status, RowStatus::Done);
    assert_eq!(child.link.as_deref(), Some("https://h/coder/s2"));

    // Compaction writes old results to the log again.
    rows.forget(|row| row.id == "agent:i1");
    rows.end_turn();
    rows.call(&[call("b", "agent", json!({}))]);
    rows.settle(&[output], &link);
    assert_eq!(rows.all().len(), 2);
}

#[test]
fn forget_keeps_rows_that_run_or_are_not_shown() {
    let mut rows = running("bash_exec", json!({}));
    rows.close_group();
    rows.child(&progress("i1", Running), None);
    rows.child(&progress("i2", Done), None);
    rows.child(&progress("i3", Done), None);
    rows.forget(|row| row.id != "agent:i3");
    let ids: Vec<String> = rows.all().into_iter().map(|row| row.id).collect();
    assert_eq!(ids, ["tool:1", "agent:i1", "agent:i3"]);
}

#[test]
fn a_long_turn_keeps_the_record_small() {
    let mut rows = Rows::default();
    for n in 0..5_000 {
        let id = n.to_string();
        rows.call(&[call(&id, "bash_exec", json!({"command": "x".repeat(500)}))]);
        rows.settle(&[ok(&id)], &no_link);
    }
    let row = &rows.all()[0];
    assert_eq!(row.title, "Running a command ×5000");
    assert!(row.details.chars().count() <= 3_000);
    assert!(row.details.ends_with("…more calls not listed"));
    assert!(serde_json::to_vec(&rows).unwrap().len() < 10_000);
}

#[test]
fn details_only_grow_and_end_at_their_limit() {
    let mut rows = Rows::default();
    let mut before = String::new();
    for n in 0..100 {
        let id = n.to_string();
        rows.call(&[call(&id, "look", json!({}))]);
        rows.started(&id, Some(&"&*".repeat(15 + n % 7)));
        let details = rows.all()[0].details.clone();
        assert!(details.starts_with(&before));
        assert!(details.chars().count() <= 3_000);
        before = details;
    }
    let (lines, marker) = before.rsplit_once('\n').unwrap();
    assert_eq!(marker, "…more calls not listed");
    let is_whole = |line: &str| line.replace("&amp;\\*", "").is_empty();
    assert!(lines.lines().all(is_whole), "{lines}");
}

/// Slack reads the details as Markdown, but not the title.
#[test]
fn text_from_tools_stays_on_one_line_and_is_shown_literally() {
    let mut rows = Rows::default();
    rows.call(&[call("a", "x<*y*>&_z_", json!({}))]);
    rows.started("a", Some("rm *.o *.a &&\n  ls __init__.py"));
    let row = &rows.all()[0];
    assert_eq!(row.title, "x<*y*>&_z_");
    assert_eq!(
        row.details,
        r"rm \*\.o \*\.a &amp;&amp; ls \_\_init\_\_\.py"
    );
}

#[test]
fn each_character_that_markdown_may_read_is_escaped() {
    let mut rows = running("look", json!({}));
    rows.started("a", Some(r#"\`*_~[]{}()#+-=.!|:&<> a"',;/@$%^?1é"#));
    assert_eq!(
        rows.all()[0].details,
        r#"\\\`\*\_\~\[\]\{\}\(\)\#\+\-\=\.\!\|\:&amp;&lt;&gt; a"',;/@$%^?1é"#
    );
}

#[test]
fn a_long_line_is_cut() {
    let line = |summary: String| {
        let mut rows = running("look", json!({}));
        rows.started("a", Some(&summary));
        rows.all()[0].details.clone()
    };
    let whole = "\u{e9}".repeat(200);
    assert_eq!(line(whole.clone()), whole);
    assert_eq!(
        line(format!("{whole}\u{e9}")),
        format!("{}\u{2026}", "\u{e9}".repeat(199))
    );
}

#[test]
fn a_failed_line_keeps_the_limit_of_a_line() {
    let mut rows = running("look", json!({}));
    rows.started("a", Some(&"x".repeat(200)));
    rows.settle(&[failed("a")], &no_link);
    let details = rows.all()[0].details.clone();
    let line = details.lines().nth(1).unwrap();
    assert_eq!(line, format!("Failed\\: {}\u{2026}", "x".repeat(191)));
}

#[test]
fn a_long_title_is_cut_but_not_its_suffix() {
    let x = |n| "x".repeat(n);
    // No character takes more room than another.
    let y = |n| "&".repeat(n);
    // The title of two tools, while their calls run and once the turn ended on them. The first
    // name takes 202 characters of it.
    let title = |second: &str| {
        let mut rows = running(&x(200), json!({}));
        rows.call(&[call("b", second, json!({}))]);
        let running = rows.all()[0].title.clone();
        rows.end_turn();
        (running, rows.all()[0].title.clone())
    };
    let whole = |second: String| format!("{}, {second}", x(200));
    assert_eq!(title(&y(54)).0, whole(y(54)));
    assert_eq!(title(&y(55)).0, whole(format!("{}\u{2026}", y(53))));
    // What happened to the calls is never cut off.
    assert_eq!(
        title(&y(100)).1,
        whole(format!("{}\u{2026} (stopped)", y(43)))
    );
}

#[test]
fn a_title_gets_a_suffix_without_any_escaping() {
    let suffix = " (continued below)";
    assert_eq!(
        title_with("a & *b* <c>", suffix),
        "a & *b* <c> (continued below)"
    );
    let cut = title_with(&"<&*".repeat(100), suffix);
    assert_eq!(cut, format!("{}\u{2026}{suffix}", "<&*".repeat(79)));
    assert_eq!(cut.chars().count(), 256);
}

#[test]
fn an_empty_record_reads_as_no_rows() {
    let rows: Rows = serde_json::from_str("{}").unwrap();
    assert_eq!(rows, Rows::default());
    assert!(rows.is_empty());
}

#[test]
fn saved_rows_are_read_back() {
    let mut rows = running("bash_exec", json!({"command": "ls"}));
    rows.child(&progress("i1", Failed), Some("https://h/s2".to_owned()));
    assert_eq!(saved_and_read(&rows), rows);
}

fn ids(rows: &Rows) -> Vec<String> {
    rows.all().into_iter().map(|row| row.id).collect()
}

#[test]
fn a_new_sub_agent_closes_the_group() {
    let mut rows = running("bash_exec", json!({}));
    rows.call(&[call("b", "fs_ls", json!({}))]);
    rows.child(&progress("i1", Running), None);
    rows.call(&[call("c", "fs_ls", json!({}))]);
    assert_eq!(ids(&rows), ["tool:1", "agent:i1", "tool:2"]);
    // The closed group's calls are still waited for.
    assert_eq!(rows.all()[0].status, RowStatus::Running);
    rows.started("a", Some("ls"));
    rows.settle(&[ok("a"), ok("b")], &no_link);
    assert_eq!(rows.all()[0].status, RowStatus::Done);
    assert_eq!(rows.all()[0].details, "ls");
}

#[test]
fn a_sub_agent_first_seen_in_a_result_closes_the_group() {
    let mut rows = running("agent", json!({}));
    rows.call(&[call("b", "fs_ls", json!({}))]);
    let report = json!({"sub_agent_progress": progress("i1", Done)});
    rows.settle(&[result(Some("a"), "agent", report), ok("b")], &no_link);
    rows.call(&[call("c", "fs_ls", json!({}))]);
    assert_eq!(ids(&rows), ["tool:1", "agent:i1", "tool:2"]);
    assert_eq!(rows.all()[0].status, RowStatus::Done);
}

#[test]
fn a_known_sub_agent_leaves_the_group_open() {
    let mut rows = Rows::default();
    rows.child(&progress("i1", Running), None);
    rows.call(&[call("a", "fs_ls", json!({}))]);
    rows.child(&progress("i1", Running), None);
    rows.child(&progress("i1", Done), None);
    rows.call(&[call("b", "fs_ls", json!({}))]);
    assert_eq!(ids(&rows), ["agent:i1", "tool:1"]);
}

#[test]
fn a_corrected_sub_agent_leaves_the_group_open() {
    let mut rows = Rows::default();
    rows.child(&progress("i1", Failed), None);
    rows.forget(|_| true);
    rows.call(&[call("a", "fs_ls", json!({}))]);
    rows.child(&progress("i1", Done), None);
    rows.call(&[call("b", "fs_ls", json!({}))]);
    assert_eq!(ids(&rows), ["tool:1", "agent:i1"]);
}

#[test]
fn a_held_row_of_a_failed_sub_agent_still_only_grows() {
    let mut rows = Rows::default();
    rows.child(&progress("i1", Failed), None);
    rows.end_turn();
    rows.call(&[call("a", "fs_ls", json!({}))]);
    rows.child(&progress("i1", Done), None);
    assert_eq!(
        rows.all()[0].details,
        "failed · 1m 5s · 3 tool calls\ndone · 1m 5s · 3 tool calls"
    );
}

#[test]
fn a_held_row_of_a_sub_agent_left_running_stays_as_it_is() {
    let mut rows = Rows::default();
    rows.child(&progress("i1", Running), None);
    rows.end_turn();
    let left = rows.all();
    rows.call(&[call("a", "fs_ls", json!({}))]);
    rows.child(&progress("i1", Done), None);
    assert_eq!(rows.all()[0], left[0]);
    assert_eq!(rows.all().len(), 2);
}

#[test]
fn a_sub_agent_unknown_to_a_turn_that_ended_gets_no_row() {
    let mut rows = Rows::default();
    rows.end_turn();
    rows.child(&progress("i1", Running), None);
    rows.child(&progress("i2", Failed), None);
    assert!(rows.is_empty());
    rows.call(&[call("a", "fs_ls", json!({}))]);
    rows.child(&progress("i1", Running), None);
    assert_eq!(ids(&rows), ["tool:1", "agent:i1"]);
}

#[test]
fn a_name_stays_on_one_line() {
    let mut rows = running("my\n  tool", json!({}));
    let progress = SubAgentProgress {
        agent: "co\n\tder".to_owned(),
        ..progress("i1", Running)
    };
    rows.child(&progress, None);
    let titles: Vec<String> = rows.all().into_iter().map(|row| row.title).collect();
    assert_eq!(titles, ["my tool", "co der"]);
}

#[test]
fn an_absurd_name_does_not_fill_the_record() {
    let name = "x".repeat(100_000);
    let mut rows = Rows::default();
    rows.call(&[anonymous(&name, json!({"n": 1}))]);
    let progress = SubAgentProgress {
        agent: name.clone(),
        ..progress("i1", Running)
    };
    rows.child(&progress, None);
    assert!(serde_json::to_vec(&rows).unwrap().len() < 2_000);
    rows.settle(&[result(None, &name, json!({}))], &no_link);
    assert_eq!(rows.all()[0].status, RowStatus::Done);
}

/// A session that waits for a person is idle, although its turn isn't over.
fn paused() -> Rows {
    let mut rows = running("bash_exec", json!({}));
    rows.child(&progress("i1", Running), None);
    rows.pause();
    assert_eq!(rows.all(), []);
    assert!(!rows.is_empty());
    saved_and_read(&rows)
}

#[test]
fn a_pause_ends_when_something_happens_to_a_row() {
    let changes: [fn(&mut Rows); 5] = [
        |rows| rows.call(&[call("b", "bash_exec", json!({}))]),
        |rows| rows.settle(&[ok("a")], &no_link),
        |rows| rows.started("a", Some("ls")),
        |rows| rows.child(&progress("i1", Done), None),
        |rows| rows.child(&progress("i2", Running), None),
    ];
    for (number, change) in changes.into_iter().enumerate() {
        let mut rows = paused();
        change(&mut rows);
        assert!(rows.all().len() >= 2, "change {number}");
    }
    let mut rows = paused();
    rows.end_turn();
    assert_eq!(rows.all()[0].title, "Running a command (stopped)");
}

#[test]
fn a_pause_goes_on_when_nothing_changes() {
    let mut rows = paused();
    rows.call(&[]);
    rows.settle(&[ok("unknown")], &no_link);
    rows.started("unknown", None);
    rows.child(&progress("i1", Running), None);
    rows.forget(|_| true);
    assert_eq!(rows, paused());
}

#[test]
fn the_wait_for_a_person_ends_when_the_turn_goes_on_or_ends() {
    let changes: [fn(&mut Rows); 4] = [
        |rows| rows.waits = false,
        |rows| rows.settle(&[ok("a")], &no_link),
        |rows| rows.call(&[call("b", "bash_exec", json!({}))]),
        Rows::end_turn,
    ];
    for (number, change) in changes.into_iter().enumerate() {
        let mut rows = running("bash_exec", json!({}));
        rows.waits = true;
        rows.pause();
        let mut rows = saved_and_read(&rows);
        rows.settle(&[ok("unknown")], &no_link);
        assert!(rows.waits, "change {number}");
        change(&mut rows);
        assert!(!rows.waits, "change {number}");
    }
}

#[test]
fn rows_that_are_over_do_not_pause() {
    let mut rows = running("bash_exec", json!({}));
    rows.end_turn();
    let all = rows.all();
    rows.pause();
    assert_eq!(rows.all(), all);
}
