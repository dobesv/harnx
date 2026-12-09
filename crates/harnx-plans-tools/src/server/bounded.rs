//! The result cap on `get_plan`, `get_task` and `get_note`.
//!
//! A document can carry a body far larger than a model should take in one
//! result. Its original is already stored, and `attachment_read` renders the
//! plan or item URL as Markdown, so an oversized result becomes a preview of
//! that Markdown with a hint to read the rest from the URL; nothing new is
//! stored.

use harnx_core::cid_url::CidUrl;
use harnx_toolset_server::output_policy::{OutputPolicy, ResultShape};
use harnx_toolset_server::result_limits::{result_limit_notice, FitJob, DEFAULT_MAX_RESULT_BYTES};
use rmcp::model::{CallToolResult, ContentBlock, ErrorData};
use serde_json::Value;

use super::handlers::OperationContext;
use super::store::{result_document, result_text_with_resources, ResponseResource};

/// Compact serialized bytes allowed in one `get_*` result.
pub(crate) const MAX_RESULT_BYTES: usize = DEFAULT_MAX_RESULT_BYTES;

/// What a `get_*` handler read: its JSON view and the URL that renders it.
pub(crate) struct ReadDocument {
    /// Names the document in the notice, e.g. "Task".
    pub(crate) subject: &'static str,
    pub(crate) url: CidUrl,
    pub(crate) value: Value,
    pub(crate) resources: Vec<ResponseResource>,
}

/// The document's result, unchanged when it fits [`MAX_RESULT_BYTES`] and a
/// bounded preview otherwise. Never turns a read into an error.
pub(crate) async fn bounded_document(
    context: &OperationContext<'_>,
    document: ReadDocument,
) -> Result<CallToolResult, ErrorData> {
    let ReadDocument {
        subject,
        url,
        value,
        resources,
    } = document;
    let result = result_document(value, resources.clone(), context.structured_result)?;
    if serialized_len(&result) <= MAX_RESULT_BYTES {
        return Ok(result);
    }
    let (original, shape) = match harnx_blob_store::plans::render(context.jetstream, &url).await {
        Ok(rendered) => (rendered.markdown, ResultShape::Markdown),
        Err(error) => {
            log::warn!("rendering {url} for an oversized result preview failed: {error:#}");
            (document_text(&result), ResultShape::Json)
        }
    };
    let url = url.to_string();
    // The URL always reads back as rendered Markdown, whatever the preview is.
    let notice = result_limit_notice(
        subject,
        MAX_RESULT_BYTES,
        original.len(),
        "text/markdown",
        Some(&url),
    );
    let mime = match shape {
        ResultShape::Markdown => "text/markdown",
        _ => "application/json",
    };
    let job = FitJob {
        source: original.into(),
        mime: mime.to_owned(),
        policy: OutputPolicy {
            shape,
            ..OutputPolicy::default()
        },
        url: Some(url),
        notice: notice.clone(),
        budget: MAX_RESULT_BYTES,
        wrap: Box::new(move |text| {
            result_text_with_resources(text, resources.clone())
                .ok()
                .and_then(|result| serde_json::to_value(result).ok())
                .unwrap_or(Value::Null)
        }),
    };
    let fitted = job
        .run()
        .await
        .and_then(|value| serde_json::from_value(value).ok());
    Ok(fitted.unwrap_or_else(|| CallToolResult::success(vec![ContentBlock::text(notice)])))
}

fn serialized_len(result: &CallToolResult) -> usize {
    serde_json::to_vec(result).map_or(usize::MAX, |bytes| bytes.len())
}

/// The JSON text a result carries, for previewing when rendering fails.
fn document_text(result: &CallToolResult) -> String {
    if let Some(value) = &result.structured_content {
        return value.to_string();
    }
    result
        .content
        .first()
        .and_then(|block| block.as_text())
        .map(|text| text.text.clone())
        .unwrap_or_default()
}
