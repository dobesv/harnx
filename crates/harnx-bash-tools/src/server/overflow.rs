//! Model-only overflow presentation, measured around the complete command result.
use super::{invalid_params, CallToolResult, ContentBlock, ErrorData};
use harnx_core::safety::{sanitize_output_text, truncate_output, TruncateOpts};
use harnx_structure::overflow::{self, OverflowMode, OverflowOutline};
use serde_json::json;

pub(super) use super::strict_output::{command_opts, enforce, selected_streams, DeliveryState};

const FALLBACK_BUDGET_DIVISORS: [usize; 3] = [2, 4, 8];

pub(super) fn policy(
    requested: Option<OverflowMode>,
    selected: bool,
) -> Result<OverflowMode, ErrorData> {
    OverflowMode::resolve(
        requested,
        selected,
        crate::toolset::invocation_wants_structured_result(),
    )
    .map_err(invalid_params)
}

pub(super) struct Report<'a> {
    pub marker: &'a str,
    pub fallback: &'a str,
    pub stdout: &'a str,
    pub stderr: &'a str,
    pub execution_id: &'a str,
    pub mode: OverflowMode,
    pub opts: &'a TruncateOpts,
    pub complete: bool,
    pub status: &'static str,
    pub exit_code: Option<i32>,
}

fn insert(mut result: CallToolResult, marker: &str, block: &str) -> CallToolResult {
    for content in &mut result.content {
        if let ContentBlock::Text(text) = content {
            text.text = text.text.replacen(marker, block, 1);
        }
    }
    result
}

fn frame(name: &str, text: &str) -> String {
    format!("<!-- start {name} -->\n```\n{text}\n```\n<!-- end {name} -->")
}

#[derive(serde::Serialize)]
#[serde(transparent)]
struct Fitted {
    result: CallToolResult,
    #[serde(skip)]
    block: String,
}

pub(super) async fn present(skeleton: CallToolResult, report: Report<'_>) -> CallToolResult {
    let original = insert(skeleton.clone(), report.marker, report.fallback);
    if report.mode == OverflowMode::Error {
        return strict_result(skeleton, &report);
    }
    if report.mode == OverflowMode::HeadTail {
        return original;
    }
    let mut candidates = Vec::new();
    for source in [report.stdout, report.stderr] {
        candidates.push(prepare_candidate(source, &report).await);
    }
    if candidates.iter().all(Option::is_none) {
        return unavailable(skeleton, &report, original);
    }
    if let Some(result) = fit_pair(&candidates, &skeleton, &report) {
        return result;
    }
    let mut blocks = [
        ordinary_block(report.stdout, "stdout", &report),
        ordinary_block(report.stderr, "stderr", &report),
    ];
    let mut outlined = [false; 2];
    let mut result = None;
    for (i, candidate) in candidates.into_iter().enumerate() {
        let Some(candidate) = candidate else { continue };
        let mut next = fit_stream(&candidate, &skeleton, &report, &blocks, i);
        if next.is_none() && !outlined[1 - i] {
            let name = ["stdout", "stderr"][1 - i];
            let source = [report.stdout, report.stderr][1 - i];
            blocks[1 - i] = frame(name, &diagnostic(source, name, report.execution_id));
            next = fit_stream(&candidate, &skeleton, &report, &blocks, i);
        }
        if let Some(next) = next {
            blocks[i] = next.block;
            outlined[i] = true;
            result = Some(next.result);
        }
    }
    result.unwrap_or_else(|| unavailable(skeleton, &report, original))
}

async fn prepare_candidate(source: &str, report: &Report<'_>) -> Option<OverflowOutline> {
    // Lossy or unfinished capture cannot establish a complete original snapshot.
    if !report.complete
        || source.len() > harnx_structure::MAX_SOURCE_BYTES
        || source.contains('\u{fffd}')
        || !overflow::exceeds(source, report.opts)
    {
        return None;
    }
    OverflowOutline::prepare(source, None).await
}

fn diagnostic(source: &str, stream: &str, id: &str) -> String {
    let mut tail = overflow::diagnostic_tail(source);
    if tail != sanitize_output_text(source) {
        tail.push_str(&format!(
            "\n[{stream} diagnostic preview truncated; original: read_exec_log {}]",
            json!({"execution_id":id,"stream":stream,"offset":1})
        ));
    }
    tail
}

fn fit_stream(
    candidate: &OverflowOutline,
    skeleton: &CallToolResult,
    report: &Report<'_>,
    blocks: &[String; 2],
    i: usize,
) -> Option<Fitted> {
    candidate.fit(report.opts.max_output_bytes, |page| {
        let block = outline_block(page, report, i);
        let mut proposed = blocks.clone();
        proposed[i] = block;
        Fitted {
            result: insert(skeleton.clone(), report.marker, &proposed.join("\n\n")),
            block: proposed[i].clone(),
        }
    })
}

fn outline_block(
    page: &harnx_structure::navigation::NavigationPage,
    report: &Report<'_>,
    i: usize,
) -> String {
    let name = ["stdout", "stderr"][i];
    let common = json!({"execution_id":report.execution_id,"stream":name,"language":page.fields["language"]});
    let mut text = overflow::text(page, "read_exec_log", &common);
    if i == 1 || report.exit_code.is_some_and(|code| code != 0) {
        text.push_str(&format!(
            "\n{name} error/diagnostic tail:\n{}",
            diagnostic([report.stdout, report.stderr][i], name, report.execution_id)
        ));
    }
    frame(name, &text)
}

fn ordinary_block(source: &str, stream: &str, report: &Report<'_>) -> String {
    let mut text = truncate_output(source, report.opts);
    if text != sanitize_output_text(source) {
        text.push_str(&format!(
            "\n[{stream} truncated; original: read_exec_log {}]",
            json!({"execution_id":report.execution_id,"stream":stream,"offset":1})
        ));
    }
    frame(stream, &text)
}

fn fit_pair(
    candidates: &[Option<OverflowOutline>],
    skeleton: &CallToolResult,
    report: &Report<'_>,
) -> Option<CallToolResult> {
    let first = candidates[0].as_ref()?;
    let second = candidates[1].as_ref()?;
    let minimum = second.page(1)?;
    let second_block = outline_block(&minimum, report, 1);
    // Reserve a real complete stderr discovery page before growing stdout.
    let fitted = first.fit(report.opts.max_output_bytes, |page| {
        let block = outline_block(page, report, 0);
        let text = format!("{block}\n\n{second_block}");
        Fitted {
            result: insert(skeleton.clone(), report.marker, &text),
            block,
        }
    })?;
    let blocks = [fitted.block, second_block];
    Some(
        fit_stream(second, skeleton, report, &blocks, 1)
            .map(|fit| fit.result)
            .unwrap_or(fitted.result),
    )
}

fn unavailable(
    skeleton: CallToolResult,
    report: &Report<'_>,
    original: CallToolResult,
) -> CallToolResult {
    if report.mode == OverflowMode::Outline
        && [report.stdout, report.stderr]
            .iter()
            .any(|source| overflow::exceeds(source, report.opts))
    {
        bounded_fallback(skeleton, report)
    } else {
        original
    }
}

fn bounded_fallback(skeleton: CallToolResult, report: &Report<'_>) -> CallToolResult {
    let notice = "[Outline unavailable; using head/tail.]";
    let budget = report.opts.max_output_bytes;
    let original = insert(
        skeleton.clone(),
        report.marker,
        &format!("{notice}\n{}", report.fallback),
    );
    if fits(&original, budget) {
        return original;
    }
    for divisor in FALLBACK_BUDGET_DIVISORS {
        let opts = TruncateOpts {
            max_output_bytes: budget / divisor,
            ..report.opts.clone()
        };
        let reduced = Report {
            opts: &opts,
            ..*report
        };
        let blocks = [
            ordinary_block(report.stdout, "stdout", &reduced),
            ordinary_block(report.stderr, "stderr", &reduced),
        ];
        let result = insert(
            skeleton.clone(),
            report.marker,
            &format!("{notice}\n{}", blocks.join("\n\n")),
        );
        if fits(&result, budget) {
            return result;
        }
    }
    let diagnostic = format!(
        "{notice}\nstdout diagnostic tail:\n{}\nstderr diagnostic tail:\n{}",
        diagnostic(report.stdout, "stdout", report.execution_id),
        diagnostic(report.stderr, "stderr", report.execution_id)
    );
    let compact = compact_result(&skeleton, report, &diagnostic);
    if fits(&compact, budget) {
        return compact;
    }
    overflow::fallback(budget, |notice| compact_result(&skeleton, report, notice))
}

fn compact_result(skeleton: &CallToolResult, report: &Report<'_>, notice: &str) -> CallToolResult {
    let text = format!("status: {}\nexit_code: {}\nexecution_id: {}\n{notice}\nReport details omitted; read retained streams with read_exec_log {} (change stream to stderr for diagnostics).", report.status, json!(report.exit_code), json!(report.execution_id), json!({"execution_id":report.execution_id,"stream":"stdout","offset":1,"on_overflow":"head_tail"}));
    let mut result = CallToolResult::success(vec![ContentBlock::text(text)]);
    result.is_error = skeleton.is_error;
    result
}

pub(super) fn fits(result: &CallToolResult, budget: usize) -> bool {
    serde_json::to_vec(result).is_ok_and(|bytes| bytes.len() <= budget)
}

fn strict_result(skeleton: CallToolResult, report: &Report<'_>) -> CallToolResult {
    let streams = [report.stdout, report.stderr].map(|source| {
        overflow::line_window(
            &sanitize_output_text(source),
            Some(report.opts.head_lines),
            Some(report.opts.tail_lines),
        )
    });
    let result = insert(
        skeleton,
        report.marker,
        &format!(
            "{}\n\n{}",
            frame("stdout", &streams[0]),
            frame("stderr", &streams[1])
        ),
    );
    enforce(
        result,
        report.opts.max_output_bytes,
        DeliveryState {
            status: report.status,
            exit_code: report.exit_code,
            execution_id: report.execution_id,
        },
        None,
    )
}
