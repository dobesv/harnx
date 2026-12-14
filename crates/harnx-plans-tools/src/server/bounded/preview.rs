//! Preview only the selected in-memory document. Outline rows are discovery
//! hints, not attachment IDs: attachment rendering has different byte offsets.

use harnx_core::safety::{truncate_output, TruncateOpts};
use harnx_structure::overflow::{OverflowMode, OverflowOutline};
use harnx_structure::FormatHint;
use rmcp::model::{CallToolResult, ErrorData};
use serde::Serialize;

use super::{serialized_len, ReadDocument};
use crate::server::store::{result_structured, result_text_with_resources};

const FIT_ATTEMPTS: usize = 8;
const MIN_SHRINK: usize = 32;

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum PreviewStatus {
    Preview,
}

/// Never pass a preview off as a document with a partially returned body.
#[derive(Serialize)]
struct DocumentPreview<'a> {
    status: PreviewStatus,
    preview: &'a str,
    recovery: &'a str,
}

pub(super) async fn document(
    document: ReadDocument,
    structured: bool,
    mode: OverflowMode,
    budget: usize,
    recovery: String,
) -> Result<CallToolResult, ErrorData> {
    tokio::task::spawn_blocking(move || fit(document, structured, mode, budget, &recovery))
        .await
        .map_err(|_| ErrorData::internal_error("plans preview worker failed", None))?
}

fn fit(
    document: ReadDocument,
    structured: bool,
    mode: OverflowMode,
    budget: usize,
    recovery: &str,
) -> Result<CallToolResult, ErrorData> {
    let notice = format!(
        "[{} preview: selected response exceeded max_output_bytes={budget}; not a complete document.]",
        document.subject,
    );
    let build = |preview: &str| -> Result<CallToolResult, ErrorData> {
        if structured {
            let value = serde_json::to_value(DocumentPreview {
                status: PreviewStatus::Preview,
                preview,
                recovery,
            })
            .map_err(|error| ErrorData::internal_error(error.to_string(), None))?;
            Ok(result_structured(value))
        } else {
            result_text_with_resources(
                format!("{notice}\n{preview}\n{recovery}"),
                document.resources.clone(),
            )
        }
    };
    let minimal = build("")?;
    let minimal_size = serialized_len(&minimal);
    if minimal_size > budget {
        return Err(ErrorData::invalid_params(
            format!("Output overflow: max_output_bytes={budget} cannot fit a plans preview envelope; increase max_output_bytes or select fewer body lines."),
            None,
        ));
    }
    let body = document.value["body"].as_str().unwrap_or_default();
    let source = if body.is_empty() {
        serde_json::to_string_pretty(&document.value).unwrap_or_default()
    } else {
        body.to_owned()
    };
    if mode != OverflowMode::HeadTail {
        if let Some(result) = fit_outline(&source, budget, &minimal, &build) {
            return Ok(result);
        }
    }
    fit_text(&source, mode, budget, minimal, build)
}

fn fit_outline(
    source: &str,
    budget: usize,
    minimal: &CallToolResult,
    build: &impl Fn(&str) -> Result<CallToolResult, ErrorData>,
) -> Option<CallToolResult> {
    let outline = OverflowOutline::prepare_blocking(source, &FormatHint::default())?;
    outline.fit(budget, |page| {
        let rows = page.fields["entries"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|entry| entry["signature"].as_str())
            .collect::<Vec<_>>()
            .join("\n");
        // No navigation IDs: the selected body isn't the separately rendered
        // stored Markdown that attachment reads index.
        build(&format!("Preview outline (selected body):\n{rows}"))
            .unwrap_or_else(|_| minimal.clone())
    })
}

fn fit_text(
    source: &str,
    mode: OverflowMode,
    budget: usize,
    minimal: CallToolResult,
    build: impl Fn(&str) -> Result<CallToolResult, ErrorData>,
) -> Result<CallToolResult, ErrorData> {
    let minimal_size = serialized_len(&minimal);
    let room = budget - minimal_size;
    let mut available = room;
    // Escaping can multiply text size. Bounded retries account for the full
    // envelope, and the checked minimal preview is always a safe fallback.
    for _ in 0..FIT_ATTEMPTS {
        let text = truncate_output(
            source,
            &TruncateOpts {
                head_lines: usize::MAX,
                tail_lines: usize::MAX,
                max_output_bytes: available,
                ..Default::default()
            },
        );
        let text = if mode == OverflowMode::Outline {
            format!("Outline unavailable within budget; head/tail preview:\n{text}")
        } else {
            text
        };
        let result = build(&text)?;
        let size = serialized_len(&result);
        if size <= budget {
            return Ok(result);
        }
        let used = size - minimal_size;
        available = ((available as u128 * room as u128 / used as u128) as usize)
            .min(available.saturating_sub(1 + available / MIN_SHRINK));
    }
    Ok(minimal)
}
