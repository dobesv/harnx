use crate::handlers::AttachmentReadParams;
use crate::script_result::ResultStyle;
use harnx_blob_store::ResolvedBlob;
use harnx_core::safety::TruncateOpts;
use harnx_structure::overflow::{self, OverflowMode, OverflowOutline};
use harnx_toolset_server::content::WithAudience;
use rmcp::model::{CallToolResult, ContentBlock, Role};
use serde_json::json;

pub(crate) fn policy(
    params: &AttachmentReadParams,
    style: ResultStyle,
) -> Result<OverflowMode, String> {
    if params
        .language
        .as_deref()
        .is_some_and(|name| overflow::named_format(name).is_none())
    {
        return Err("Unsupported language hint".into());
    }
    let selected = [
        params.offset.is_some(),
        params.limit.is_some(),
        params.head_lines.is_some(),
        params.tail_lines.is_some(),
        params.grep.is_some(),
        params.byte_offset.is_some(),
        params.byte_limit.is_some(),
        params.is_structural(),
        params.max_depth.is_some(),
    ]
    .contains(&true);
    OverflowMode::resolve(params.on_overflow, selected, style == ResultStyle::Script)
}

pub(crate) async fn read(
    blob: &ResolvedBlob,
    params: &AttachmentReadParams,
    mode: OverflowMode,
) -> Option<CallToolResult> {
    if matches!(mode, OverflowMode::HeadTail | OverflowMode::Error)
        || (mode == OverflowMode::Auto && blob.bytes.len() > harnx_structure::MAX_SOURCE_BYTES)
        || (!crate::handlers::is_text_mime(&crate::handlers::normalize_mime_base(&blob.mime_type))
            && overflow::mime_format(&blob.mime_type).is_none())
    {
        return None;
    }
    let source = std::str::from_utf8(&blob.bytes).ok()?;
    let opts = TruncateOpts {
        max_output_bytes: params
            .max_output_bytes
            .unwrap_or(TruncateOpts::default().max_output_bytes),
        ..Default::default()
    };
    if !overflow::exceeds(source, &opts) {
        return None;
    }
    // Same resolution as the structural read path, so preview IDs and paths
    // select the same entries when passed back to attachment_read.
    let hint = harnx_structure::FormatHint {
        language: params.language.as_deref(),
        mime: Some(&blob.mime_type),
        path: None,
    };
    if let Some(outline) = OverflowOutline::prepare_hint(source, &hint).await {
        let common = json!({"url":params.url,"language":outline.index.format.name()});
        let result = outline.fit(opts.max_output_bytes, |page| {
            CallToolResult::success(vec![
                ContentBlock::text(overflow::text(page, "attachment_read", &common))
                    .with_audience(vec![Role::Assistant]),
                ContentBlock::text(
                    "Read a bounded table of contents instead of truncated attachment text",
                )
                .with_audience(vec![Role::User]),
            ])
        });
        if result.is_some() {
            return result;
        }
    }
    if mode == OverflowMode::Outline {
        return Some(overflow::fallback(opts.max_output_bytes, |notice| {
            CallToolResult::success(vec![ContentBlock::text(notice)])
        }));
    }
    None
}
