//! Output tests for in-place progress-line rewriting in `CliAgentEventSink`.
//!
//! They capture stdout and stderr with `dup2` into one file (nextest only)
//! and set the terminal flags by hand, since the captured streams are never
//! terminals.

use super::*;
use crate::test_utils::capture_output;
use harnx_core::pending_interaction::{ApprovalRef, PendingInteractionRequest};

const REWRITE: &str = "\x1b[1A\r\x1b[J";

fn sink(stderr_terminal: bool, stdout_terminal: bool) -> CliAgentEventSink {
    harnx_core::require_nextest();
    let sink = CliAgentEventSink::new(
        false,
        RenderOptions::default(),
        harnx_core::abort::create_abort_signal(),
    );
    {
        let mut state = sink.state.lock().unwrap();
        state.stdout_is_terminal = stdout_terminal;
        state.progress_lines = ProgressLines::fixed(stderr_terminal, || Some(200));
    }
    sink
}

/// Register an in-flight tool call that started `elapsed_ms` ago.
fn start_tool(sink: &CliAgentEventSink, id: &str, name: &str, elapsed_ms: u64) {
    sink.state.lock().unwrap().tool_timers.in_flight.insert(
        id.to_string(),
        ToolCallTimerEntry {
            tool_name: name.to_string(),
            started: Instant::now() - Duration::from_millis(elapsed_ms),
            last_reported_bucket: 0,
        },
    );
}

/// Move a tool call's start time back so the next tick sees `ms` more elapsed.
fn age_tool(sink: &CliAgentEventSink, id: &str, ms: u64) {
    let mut state = sink.state.lock().unwrap();
    let entry = state.tool_timers.in_flight.get_mut(id).unwrap();
    entry.started -= Duration::from_millis(ms);
}

fn still_running(name: &str, seconds: u64) -> String {
    dimmed_text(&format!("⋯ {name} still running ({seconds}s)"))
}

fn progress(invocation_id: &str, status: SubAgentProgressStatus, elapsed_ms: u64) -> AgentEvent {
    progress_with(invocation_id, status, elapsed_ms, None)
}

fn progress_with(
    invocation_id: &str,
    status: SubAgentProgressStatus,
    elapsed_ms: u64,
    pending_interaction: Option<PendingInteractionSummary>,
) -> AgentEvent {
    AgentEvent::Turn(TurnEvent::SubAgentProgress(SubAgentProgress {
        pending_interaction,
        invocation_id: invocation_id.into(),
        agent: "researcher".into(),
        session_id: format!("session-{invocation_id}"),
        status,
        elapsed_ms,
        usage: harnx_core::api_types::CompletionTokenUsage::new(Some(120), Some(45), Some(30)),
        tool_call_count: 3,
        title: None,
        tool_call_id: None,
    }))
}

fn pending(message: &str) -> PendingInteractionSummary {
    PendingInteractionSummary {
        agent: "researcher".into(),
        cluster: "__local__".into(),
        session_id: "session-inv-1".into(),
        request: PendingInteractionRequest::LegacyApproval {
            request: ApprovalRef {
                invocation_id: "inv-1".into(),
                tool_round_seq: 1,
                request_seq: 1,
                tool_call_id: "call-1".into(),
            },
        },
        tool_name: "bash_exec".into(),
        message: message.into(),
        pending_count: 0,
    }
}

fn running_line(invocation_id: &str, seconds: u64) -> String {
    dimmed_text(&format!(
        "[sub-agent] running agent=researcher session=session-{invocation_id} elapsed={seconds}s in=120 out=45 cached=30 tools=3"
    ))
}

fn notice(text: &str) -> AgentEvent {
    AgentEvent::Notice(NoticeEvent::Warning(text.into()))
}

/// Three ticks of one tool call, 10s apart.
fn tick_three_times(sink: &CliAgentEventSink) -> String {
    start_tool(sink, "call-1", "bash_wait_for_pr_stable", 10_500);
    capture_output(|| {
        sink.tool_timer_tick();
        age_tool(sink, "call-1", 10_000);
        sink.tool_timer_tick();
        age_tool(sink, "call-1", 10_000);
        sink.tool_timer_tick();
    })
}

#[test]
fn tool_timer_notices_rewrite_in_place_on_terminal() {
    let output = tick_three_times(&sink(true, true));
    let name = "bash_wait_for_pr_stable";
    assert_eq!(
        output,
        format!(
            "{}\n{REWRITE}{}\n{REWRITE}{}\n",
            still_running(name, 10),
            still_running(name, 20),
            still_running(name, 30)
        )
    );
}

#[test]
fn tool_timer_notices_print_every_line_when_stderr_is_not_a_terminal() {
    let output = tick_three_times(&sink(false, true));
    let name = "bash_wait_for_pr_stable";
    assert_eq!(
        output,
        format!(
            "{}\n{}\n{}\n",
            still_running(name, 10),
            still_running(name, 20),
            still_running(name, 30)
        )
    );
}

#[test]
fn wrapped_progress_line_moves_up_every_row() {
    let sink = sink(true, true);
    sink.state.lock().unwrap().progress_lines = ProgressLines::fixed(true, || Some(10));
    start_tool(&sink, "call-1", "bash_exec", 10_500);
    let output = capture_output(|| {
        sink.tool_timer_tick();
        age_tool(&sink, "call-1", 10_000);
        sink.tool_timer_tick();
    });
    // "⋯ bash_exec still running (10s)" is 31 columns: 4 rows of 10.
    assert_eq!(
        output,
        format!(
            "{}\n\x1b[4A\r\x1b[J{}\n",
            still_running("bash_exec", 10),
            still_running("bash_exec", 20)
        )
    );
}

#[test]
fn intervening_output_breaks_the_rewrite_chain() {
    let sink = sink(true, true);
    start_tool(&sink, "call-1", "bash_exec", 10_500);
    let output = capture_output(|| {
        sink.tool_timer_tick();
        sink.emit(notice("heads up"));
        age_tool(&sink, "call-1", 10_000);
        sink.tool_timer_tick();
        // Events that print nothing keep the chain.
        sink.emit(AgentEvent::Tool(ToolEvent::Progress {
            id: "call-1".into(),
            text: "half way".into(),
        }));
        age_tool(&sink, "call-1", 10_000);
        sink.tool_timer_tick();
    });
    assert_eq!(
        output,
        format!(
            "{}\n{}\n{}\n{REWRITE}{}\n",
            still_running("bash_exec", 10),
            warning_text("heads up"),
            still_running("bash_exec", 20),
            still_running("bash_exec", 30)
        )
    );
}

#[test]
fn streamed_stdout_breaks_the_chain_and_partial_line_is_closed() {
    let sink = sink(true, true);
    start_tool(&sink, "call-1", "bash_exec", 10_500);
    let output = capture_output(|| {
        sink.tool_timer_tick();
        sink.emit(AgentEvent::Model(ModelEvent::MessageChunk {
            blocks: vec![ContentBlock::Text("partial answer".into())],
        }));
        age_tool(&sink, "call-1", 10_000);
        sink.tool_timer_tick();
    });
    assert_eq!(
        output,
        format!(
            "{}\npartial answer\n{}\n",
            still_running("bash_exec", 10),
            still_running("bash_exec", 20)
        )
    );
    assert!(sink.state.lock().unwrap().buffer.is_empty());
}

#[test]
fn printed_tool_update_breaks_the_chain() {
    let sink = sink(true, true);
    let output = capture_output(|| {
        sink.emit(AgentEvent::Tool(ToolEvent::Started {
            id: "call-1".into(),
            name: "bash_exec".into(),
            kind: harnx_core::event::ToolKind::Other,
            markdown: None,
            input: serde_json::Value::Null,
            locations: vec![],
            coalesce_key: None,
        }));
        age_tool(&sink, "call-1", 10_500);
        sink.tool_timer_tick();
        sink.emit(AgentEvent::Tool(ToolEvent::Update {
            id: "call-1".into(),
            markdown: None,
            status: None,
            content: None,
            title: Some("waiting for checks".into()),
            kind: None,
            locations: None,
            usage: None,
        }));
        age_tool(&sink, "call-1", 10_000);
        sink.tool_timer_tick();
    });
    assert!(
        output.ends_with(&format!(
            "{}\n{}\n{}\n",
            still_running("bash_exec", 10),
            dimmed_text("[tool] bash_exec: waiting for checks"),
            still_running("bash_exec", 20)
        )),
        "{output:?}"
    );
}

#[test]
fn different_progress_keys_print_new_lines() {
    let sink = sink(true, true);
    let output = capture_output(|| {
        sink.emit(progress("a", SubAgentProgressStatus::Running, 10_000));
        sink.emit(progress("b", SubAgentProgressStatus::Running, 10_000));
        sink.emit(progress("a", SubAgentProgressStatus::Running, 20_000));
        sink.emit(progress("b", SubAgentProgressStatus::Running, 20_000));
    });
    assert!(!output.contains(REWRITE), "{output:?}");
    assert_eq!(output.lines().count(), 4, "{output:?}");
}

#[test]
fn subagent_updates_replace_started_line_and_end_with_final_state() {
    let sink = sink(true, true);
    let output = capture_output(|| {
        sink.emit(progress("inv-1", SubAgentProgressStatus::Running, 0));
        sink.emit(progress("inv-1", SubAgentProgressStatus::Running, 10_000));
        sink.emit(progress("inv-1", SubAgentProgressStatus::Running, 20_000));
        sink.emit(progress("inv-1", SubAgentProgressStatus::Done, 25_000));
    });
    let started = dimmed_text("[sub-agent] started agent=researcher session=session-inv-1");
    let done = dimmed_text(
        "[sub-agent] done agent=researcher session=session-inv-1 elapsed=25s in=120 out=45 cached=30 tools=3",
    );
    assert_eq!(
        output,
        format!(
            "{started}\n{REWRITE}{}\n{REWRITE}{}\n{REWRITE}{done}\n",
            running_line("inv-1", 10),
            running_line("inv-1", 20),
        )
    );
}

#[test]
fn awaiting_and_failed_subagent_lines_are_never_overwritten() {
    let sink = sink(true, true);
    let output = capture_output(|| {
        sink.emit(progress("inv-1", SubAgentProgressStatus::Running, 10_000));
        sink.emit(progress_with(
            "inv-1",
            SubAgentProgressStatus::Running,
            12_000,
            Some(pending("approve rm -rf build")),
        ));
        sink.emit(progress("inv-1", SubAgentProgressStatus::Running, 20_000));
        sink.emit(progress("inv-1", SubAgentProgressStatus::Failed, 21_000));
        sink.emit(progress("inv-2", SubAgentProgressStatus::Failed, 1_000));
    });
    let lines: Vec<&str> = output.lines().collect();
    assert_eq!(lines.len(), 5, "{output:?}");
    // The awaiting line replaces the running line, then stays.
    assert!(lines[1].starts_with(REWRITE), "{output:?}");
    assert!(lines[1].contains("message=approve rm -rf build"));
    assert!(!lines[2].starts_with(REWRITE), "{output:?}");
    // The failure replaces the running heartbeat and stays on screen.
    assert!(lines[3].starts_with(REWRITE), "{output:?}");
    assert!(lines[3].contains("[sub-agent] failed"));
    assert!(!lines[4].starts_with(REWRITE), "{output:?}");
}

#[test]
fn clearing_tool_timers_breaks_the_chain() {
    let sink = sink(true, true);
    let output = capture_output(|| {
        sink.emit(progress("inv-1", SubAgentProgressStatus::Running, 0));
        sink.clear_tool_timers();
        sink.emit(progress("inv-1", SubAgentProgressStatus::Running, 10_000));
    });
    let started = dimmed_text("[sub-agent] started agent=researcher session=session-inv-1");
    assert_eq!(
        output,
        format!("{started}\n{}\n", running_line("inv-1", 10))
    );
}

#[test]
fn redirected_stdout_keeps_its_partial_line_open() {
    // stderr is a terminal but stdout is not: they don't share a screen, so a
    // progress line must not inject a newline into the redirected stdout.
    let sink = sink(true, false);
    start_tool(&sink, "call-1", "bash_exec", 10_500);
    let output = capture_output(|| {
        sink.emit(AgentEvent::Model(ModelEvent::MessageChunk {
            blocks: vec![ContentBlock::Text("partial answer".into())],
        }));
        sink.tool_timer_tick();
    });
    assert_eq!(
        output,
        format!("partial answer{}\n", still_running("bash_exec", 10))
    );
    assert_eq!(sink.state.lock().unwrap().buffer, "partial answer");
}

#[test]
fn silent_events_keep_the_chain() {
    let sink = sink(true, true);
    // A tool update for a call the sink isn't tracking prints nothing.
    let untracked_update = AgentEvent::Tool(ToolEvent::Update {
        id: "unknown-call".into(),
        markdown: None,
        status: None,
        content: None,
        title: Some("ignored".into()),
        kind: None,
        locations: None,
        usage: None,
    });
    let output = capture_output(|| {
        sink.emit(progress("inv-1", SubAgentProgressStatus::Running, 0));
        sink.emit(progress("inv-1", SubAgentProgressStatus::Running, 10_000));
        sink.emit(AgentEvent::Turn(TurnEvent::Started));
        sink.emit(AgentEvent::Model(ModelEvent::Usage {
            input: 1,
            output: 1,
            cached: 0,
            cache_write: 0,
            session_label: None,
        }));
        sink.emit(AgentEvent::Session(SessionEvent::LogSeqAssigned { seq: 7 }));
        // Throttled: same 10s bucket, so nothing prints.
        sink.emit(progress("inv-1", SubAgentProgressStatus::Running, 15_000));
        sink.emit(untracked_update);
        sink.emit(progress("inv-1", SubAgentProgressStatus::Running, 20_000));
    });
    let started = dimmed_text("[sub-agent] started agent=researcher session=session-inv-1");
    assert_eq!(
        output,
        format!(
            "{started}\n{REWRITE}{}\n{REWRITE}{}\n",
            running_line("inv-1", 10),
            running_line("inv-1", 20),
        )
    );
}

#[test]
fn external_stderr_write_breaks_the_rewrite_chain() {
    static EXTERNAL: crate::stderr_guard::ExternalStderr =
        crate::stderr_guard::ExternalStderr::new();
    let sink = sink(true, true);
    sink.state.lock().unwrap().progress_lines =
        ProgressLines::fixed_with_external(true, || Some(200), &EXTERNAL);
    start_tool(&sink, "call-1", "bash_exec", 10_500);
    let output = capture_output(|| {
        sink.tool_timer_tick();
        // Like a broker notice written by `broker_notice_stderr`.
        EXTERNAL.write(|| eprintln!("broker notice"));
        age_tool(&sink, "call-1", 10_000);
        sink.tool_timer_tick();
    });
    assert_eq!(
        output,
        format!(
            "{}\nbroker notice\n{}\n",
            still_running("bash_exec", 10),
            still_running("bash_exec", 20)
        )
    );
}
