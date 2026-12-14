//! Shared command selection and output-delivery failures, independent of exit status.
use super::{BashServer, CallToolResult, ContentBlock};
use harnx_core::safety::TruncateOpts;
use harnx_structure::overflow::{self, OverflowMode};
use serde_json::json;

pub(super) fn command_opts(
    mode: OverflowMode,
    head: Option<usize>,
    tail: Option<usize>,
    max: Option<usize>,
) -> TruncateOpts {
    let mut opts = BashServer::truncate_opts_from(head, tail, max);
    if mode == OverflowMode::Error {
        let selected = head.is_some() || tail.is_some();
        opts.head_lines = head.unwrap_or(if selected { 0 } else { usize::MAX });
        opts.tail_lines = tail.unwrap_or(0);
    }
    opts
}

pub(super) struct DeliveryState<'a> {
    pub status: &'a str,
    pub exit_code: Option<i32>,
    pub execution_id: &'a str,
}

pub(super) fn enforce(
    mut result: CallToolResult,
    budget: usize,
    state: DeliveryState<'_>,
    loss: Option<&str>,
) -> CallToolResult {
    let failure = delivery_failure(budget, state, loss);
    if loss.is_none() && super::overflow::fits(&result, budget) {
        // Working-directory observations and server provenance are added later.
        // Dispatch must measure the actual final result, not a guessed reserve.
        if crate::toolset::invocation_has_context() {
            harnx_toolset_server::delivery_budget::defer(&mut result, budget, failure);
        }
        return result;
    }
    failure
}

fn delivery_failure(budget: usize, state: DeliveryState<'_>, loss: Option<&str>) -> CallToolResult {
    let DeliveryState {
        status,
        exit_code,
        execution_id: id,
    } = state;
    let reason = loss.unwrap_or("complete serialized command report exceeds byte budget");
    CallToolResult::error(vec![ContentBlock::text(format!(
        "{}\nCommand already executed; output delivery failed independently of command execution status. status: {status}\nexit_code: {}\nexecution_id: {}\nInspect retained logs with read_exec_log {} (also stream=stderr). Do not blindly rerun a command with side effects.",
        overflow::error_message(Some(budget), budget, reason), json!(exit_code), id,
        json!({"execution_id":id,"stream":"stdout","on_overflow":"error"})
    ))])
}

pub(super) fn selected_streams(
    stdout: &str,
    stderr: &str,
    opts: &TruncateOpts,
) -> (String, String) {
    let select = |text| overflow::line_window(text, Some(opts.head_lines), Some(opts.tail_lines));
    (select(stdout), select(stderr))
}

pub(super) fn finish(
    result: CallToolResult,
    budget: usize,
    outcome: &super::RunOutcome,
    id: &str,
    opts: &TruncateOpts,
) -> CallToolResult {
    let ended = super::script_result::ended(outcome.kind, outcome.status);
    enforce(
        result,
        budget,
        DeliveryState {
            status: ended.status,
            exit_code: Some(ended.exit_code),
            execution_id: id,
        },
        outcome
            .utf8_integrity
            .iter()
            .any(|integrity| {
                !integrity.window_is_valid(Some(opts.head_lines), Some(opts.tail_lines))
            })
            .then_some("captured text contains invalid UTF-8; raw bytes remain in logs"),
    )
}

pub(super) fn line_cap_notes(
    mode: OverflowMode,
    head: Option<usize>,
    tail: Option<usize>,
) -> Vec<String> {
    if mode == OverflowMode::Error {
        Vec::new()
    } else {
        harnx_toolset::line_cap_notes(head, tail)
    }
}

/// Reduce only sources with excluded malformed rows before model sanitization.
/// Otherwise erasing an unterminated final row could move the later tail window.
/// Valid sources keep their existing sanitization and selection order.
pub(super) fn model_sources<'a>(
    outcome: &'a super::RunOutcome,
    params: &super::ExecPipelineParams<'_>,
) -> [std::borrow::Cow<'a, str>; 2] {
    [0, 1].map(|index| {
        let source = [&outcome.stdout_str, &outcome.stderr_str][index];
        let integrity = &outcome.utf8_integrity[index];
        if params.overflow == OverflowMode::Error && !integrity.source_is_valid() {
            overflow::line_window(
                source,
                Some(params.truncate_opts.head_lines),
                Some(params.truncate_opts.tail_lines),
            )
            .into()
        } else {
            std::borrow::Cow::Borrowed(source.as_str())
        }
    })
}
