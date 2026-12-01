//! Model-only overflow presentation, measured around the complete command result.
use super::{invalid_params, CallToolResult, ContentBlock, ErrorData};
use harnx_core::safety::{sanitize_output_text, truncate_output, TruncateOpts};
use harnx_structure::overflow::{self, OverflowMode, OverflowOutline};
use serde_json::json;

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
    if i == 1 {
        text.push_str(&format!(
            "\nError/diagnostic tail:\n{}",
            diagnostic(report.stderr, name, report.execution_id)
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
        let block = format!("[Outline unavailable: unsupported/mixed/incomplete content or insufficient budget; using head/tail.]\n{}",report.fallback);
        insert(skeleton, report.marker, &block)
    } else {
        original
    }
}
