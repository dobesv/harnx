//! Overflow navigation never replaces an explicit source selection or script pipe.
use super::{invalid_params, ReadFileParams};
use crate::script_result::ResultStyle;
use harnx_core::safety::{TruncateOpts, DEFAULT_MAX_LINES};
use harnx_structure::overflow::{self, OverflowMode, OverflowOutline};
use harnx_structure::Format;
use harnx_toolset_server::content::WithAudience;
use rmcp::model::{CallToolResult, ContentBlock, ErrorData, Role};
use serde_json::json;
use std::path::Path;

pub(super) fn policy(
    params: &ReadFileParams,
    style: ResultStyle,
) -> Result<OverflowMode, ErrorData> {
    if params
        .language
        .as_deref()
        .is_some_and(|name| overflow::named_format(name).is_none())
    {
        return Err(invalid_params("Unsupported language hint"));
    }
    let selected = [
        params.offset.is_some(),
        params.limit.is_some(),
        params.tail.is_some(),
        params.grep.is_some(),
        params.head_lines.is_some(),
        params.tail_lines.is_some(),
        params.is_structural(),
        params.byte_offset.is_some(),
        params.max_depth.is_some(),
    ]
    .contains(&true);
    OverflowMode::resolve(params.on_overflow, selected, style == ResultStyle::Script)
        .map_err(invalid_params)
}

pub(super) async fn read(
    path: &Path,
    bytes: &[u8],
    params: &ReadFileParams,
    mode: OverflowMode,
) -> Option<CallToolResult> {
    if mode == OverflowMode::HeadTail
        || (mode == OverflowMode::Auto && bytes.len() > harnx_structure::MAX_SOURCE_BYTES)
    {
        return None;
    }
    let opts = TruncateOpts {
        max_output_bytes: params
            .max_output_bytes
            .unwrap_or(TruncateOpts::default().max_output_bytes),
        ..Default::default()
    };
    let source = match std::str::from_utf8(bytes) {
        Ok(source) => source,
        Err(_) if mode != OverflowMode::Outline => return None,
        Err(_) => {
            return would_overflow(&String::from_utf8_lossy(bytes), params, &opts)
                .then(|| unavailable(params, mode))
                .flatten()
        }
    };
    if !would_overflow(source, params, &opts) {
        return None;
    }
    let known = params
        .language
        .as_deref()
        .and_then(overflow::named_format)
        .or_else(|| Format::for_path(path).ok());
    let outline = OverflowOutline::prepare(source, known).await;
    if let Some(outline) = outline {
        let common = json!({"path":params.path, "language":outline.index.format.name()});
        let result = outline.fit(opts.max_output_bytes, |page| {
            CallToolResult::success(vec![
                ContentBlock::text(overflow::text(page, "this read tool", &common))
                    .with_audience(vec![Role::Assistant]),
                ContentBlock::text("Read a bounded table of contents instead of truncated source")
                    .with_audience(vec![Role::User]),
            ])
        });
        if result.is_some() {
            return result;
        }
    }
    unavailable(params, mode)
}

fn would_overflow(source: &str, params: &ReadFileParams, opts: &TruncateOpts) -> bool {
    overflow::read_exceeds(source, opts, params.line_numbers != Some(false))
        || source.lines().take(DEFAULT_MAX_LINES + 1).count() > DEFAULT_MAX_LINES
}

fn unavailable(params: &ReadFileParams, mode: OverflowMode) -> Option<CallToolResult> {
    if mode == OverflowMode::Outline {
        return Some(overflow::fallback(
            params
                .max_output_bytes
                .unwrap_or(TruncateOpts::default().max_output_bytes),
            |notice| CallToolResult::success(vec![ContentBlock::text(notice)]),
        ));
    }
    None
}
