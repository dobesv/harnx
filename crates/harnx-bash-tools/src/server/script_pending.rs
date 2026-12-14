//! Results a script reads for a command that has not finished, for a spawned
//! command's final state, and for a log read. They sit beside
//! `script_result.rs`, which holds the finished-command report they build on.

use super::script_result::{
    command_result, ended_with, read_log_command, status_of, CommandReport,
};
use super::supervisor::ProcessExit;
use super::{BashServer, DiffLevel, ExitKind, Path, Regex, SpawnedProcess, TruncateOpts};
use harnx_toolset_server::content::WithAudience;
use rmcp::model::{CallToolResult, ContentBlock, Role};
use serde_json::{json, Value};

/// A command that has not finished. The result has no `stdout` field, so the
/// mapping prints these fields as one JSON line.
pub(crate) struct PendingReport<'a> {
    pub execution_id: &'a str,
    /// `spawned` or `running`. A spawned command past its own deadline has
    /// finished and reports through `command_result`.
    pub status: &'a str,
    pub running_for_secs: Option<u64>,
    /// `new_message` or `caller_deadline`, when that ended the wait.
    pub stopped_by: Option<&'a str>,
    pub stdout_log_path: &'a str,
    pub stderr_log_path: &'a str,
    /// Notes beyond the one a running command always carries.
    pub extra_notes: Vec<String>,
}

/// The status reported for a process that left neither a code nor a signal.
const UNKNOWN_STATUS: i32 = 255;
const RUNNING_NOTE: &str = "still running; stdout is its status as JSON";

pub(crate) fn pending_result(report: PendingReport<'_>, summary: String) -> CallToolResult {
    let mut notes: Vec<&str> = if report.status == "running" {
        vec![RUNNING_NOTE]
    } else {
        vec![]
    };
    notes.extend(report.extra_notes.iter().map(String::as_str));
    let mut fields = json!({
        "execution_id": report.execution_id,
        "status": report.status,
        "notes": notes,
        "stdout_log_path": report.stdout_log_path,
        "stderr_log_path": report.stderr_log_path,
    });
    if let Some(secs) = report.running_for_secs {
        fields["running_for_secs"] = json!(secs);
    }
    if let Some(stopped_by) = report.stopped_by {
        fields["stopped_by"] = json!(stopped_by);
    }
    structured(fields, summary)
}

pub(super) fn structured(fields: Value, summary: String) -> CallToolResult {
    let mut result = CallToolResult::success(vec![
        ContentBlock::text(summary).with_audience(vec![Role::User])
    ]);
    result.structured_content = Some(fields);
    result
}

/// What a script-style `wait` or `status` reads and reports.
pub(super) struct ScriptStateCtx<'a> {
    pub execution_id: &'a str,
    pub entry: &'a SpawnedProcess,
    pub max_output_bytes: Option<usize>,
    pub strict: bool,
    pub head_lines: Option<usize>,
    pub tail_lines: Option<usize>,
    pub grep: Option<&'a Regex>,
    /// Notes for the line caps the call passed and a script cannot use.
    pub line_cap_notes: Vec<String>,
    /// The level the change report is rendered at.
    pub diff: DiffLevel,
}

/// The log's lines that match `grep`, each keeping its newline.
pub(super) fn matching_lines(text: String, grep: Option<&Regex>) -> String {
    let Some(regex) = grep else { return text };
    text.split_inclusive('\n')
        .filter(|line| regex.is_match(line.trim_end_matches('\n')).unwrap_or(false))
        .collect()
}

/// A log as text. Bytes that are not UTF-8 become U+FFFD rather than an
/// empty log.
pub(super) async fn read_lossy(path: &Path) -> String {
    let bytes = tokio::fs::read(path).await.unwrap_or_default();
    String::from_utf8_lossy(&bytes).into_owned()
}

impl BashServer {
    /// A spawned command's final state, reported like a finished `exec`.
    pub(super) async fn script_finished(
        &self,
        ctx: ScriptStateCtx<'_>,
        exit: &ProcessExit,
        summary: impl FnOnce(ExitKind, i32) -> String,
    ) -> CallToolResult {
        let entry = ctx.entry;
        let kind = entry.exit_kind(exit);
        let code = status_of(exit.code, exit.signal).unwrap_or(UNKNOWN_STATUS);
        let mut ended = ended_with(kind, code, exit.signal);
        ended.notes.extend(ctx.line_cap_notes.iter().cloned());
        let (stdout, stderr, loss) = load_script_streams(&ctx).await;
        // The first report of an exit takes the after-exit snapshot; every
        // later report, at whatever level, describes the same pair.
        let changes = entry
            .exit_changes
            .get_or_init(|| {
                self.snapshot_changes(
                    &entry.before_snap_ids,
                    &entry.snapshot_decision,
                    &entry.working_dir,
                    "after wait",
                )
            })
            .await;
        let (diff, diff_note) = self.script_diff(changes, ctx.diff).await;
        ended.notes.extend(diff_note);
        let result = command_result(
            CommandReport {
                execution_id: ctx.execution_id,
                status: ended.status,
                exit_code: ended.exit_code,
                stdout: &stdout,
                stderr: &stderr,
                stdout_log_path: &entry.stdout_log_path.to_string_lossy(),
                stderr_log_path: &entry.stderr_log_path.to_string_lossy(),
                max_output_bytes: if ctx.strict {
                    usize::MAX
                } else {
                    ctx.max_output_bytes
                        .unwrap_or_else(|| TruncateOpts::default().max_output_bytes)
                },
                log_command: Some(read_log_command()),
                log_unfiltered: ctx.grep.is_none(),
                notes: ended.notes,
                diff,
            },
            summary(kind, ended.exit_code),
        );
        if ctx.strict {
            super::overflow::enforce(
                result,
                ctx.max_output_bytes
                    .unwrap_or(TruncateOpts::default().max_output_bytes),
                super::overflow::DeliveryState {
                    status: ended.status,
                    exit_code: Some(ended.exit_code),
                    execution_id: ctx.execution_id,
                },
                loss.as_deref(),
            )
        } else {
            result
        }
    }
}

/// Strict pending reports carry the selected available streams without using
/// `stdout`/`stderr`, which would change the shell's running-status mapping.
pub(super) async fn strict_running_result(
    mut result: CallToolResult,
    ctx: &ScriptStateCtx<'_>,
) -> CallToolResult {
    let (stdout, stderr, loss) = load_script_streams(ctx).await;
    if let Some(fields) = result.structured_content.as_mut() {
        fields["available_stdout"] = json!(stdout);
        fields["available_stderr"] = json!(stderr);
        fields["notes"] =
            json!(["selected retained streams available at read time; process still running"]);
    }
    super::overflow::enforce(
        result,
        ctx.max_output_bytes
            .unwrap_or(TruncateOpts::default().max_output_bytes),
        super::overflow::DeliveryState {
            status: "running",
            exit_code: None,
            execution_id: ctx.execution_id,
        },
        loss.as_deref(),
    )
}

async fn load_script_streams(ctx: &ScriptStateCtx<'_>) -> (String, String, Option<String>) {
    if ctx.strict {
        let out = super::retained_stream::read_command_source(
            &ctx.entry.stdout_log_path,
            ctx.head_lines,
            ctx.tail_lines,
            ctx.grep.is_some(),
        )
        .await;
        let err = super::retained_stream::read_command_source(
            &ctx.entry.stderr_log_path,
            ctx.head_lines,
            ctx.tail_lines,
            ctx.grep.is_some(),
        )
        .await;
        let mut loss = out
            .as_ref()
            .err()
            .or(err.as_ref().err())
            .map(|e| format!("retained log could not be read completely: {e}"));
        let mut select = |s| match checked_matching_lines(s, ctx.grep) {
            Ok(text) => {
                harnx_structure::overflow::line_window(&text, ctx.head_lines, ctx.tail_lines)
            }
            Err(error) => {
                loss = Some(error);
                String::new()
            }
        };
        (
            select(out.unwrap_or_default()),
            select(err.unwrap_or_default()),
            loss,
        )
    } else {
        (
            matching_lines(read_lossy(&ctx.entry.stdout_log_path).await, ctx.grep),
            matching_lines(read_lossy(&ctx.entry.stderr_log_path).await, ctx.grep),
            None,
        )
    }
}

// qual:allow(iosp) — Regex evaluation errors must propagate rather than silently dropping matching lines in strict output.
pub(super) fn checked_matching_lines(text: String, grep: Option<&Regex>) -> Result<String, String> {
    let Some(regex) = grep else { return Ok(text) };
    let mut selected = String::new();
    for line in text.split_inclusive('\n') {
        if regex
            .is_match(line.trim_end_matches('\n'))
            .map_err(|e| format!("grep evaluation failed: {e}"))?
        {
            selected.push_str(line);
        }
    }
    Ok(selected)
}
