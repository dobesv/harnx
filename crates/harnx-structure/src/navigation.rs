//! Transport-independent outline pages and original-source selections.
use crate::{Entry, Index};
use serde_json::Value;
mod outline;
mod selection;
pub const OUTPUT_CAP: usize = 120 * 1024;
/// The error an outline page returns when its first row alone exceeds
/// `max_output_bytes`. Callers that cap the budget themselves match it to
/// give their own advice.
pub const OUTLINE_ENTRY_TOO_LARGE: &str =
    "One outline entry exceeds max_output_bytes; increase the byte budget (up to 122880).";

#[derive(Debug, Default)]
pub struct NavigationOptions {
    /// Explicit completeness policy for native readers; other callers keep existing paging.
    pub on_overflow: Option<crate::overflow::OverflowMode>,
    pub source_name: String,
    pub offset: Option<usize>,
    pub limit: Option<usize>,
    pub max_depth: Option<usize>,
    pub max_output_bytes: Option<usize>,
    /// Prefix selected source lines. Outline rows already include ranges; this flag is ignored there.
    pub line_numbers: Option<bool>,
    /// Byte offset relative to selected source, never the whole attachment/file.
    pub byte_offset: Option<usize>,
}

#[derive(Debug)]
pub struct NavigationPage {
    pub fields: Value,
    pub summary: String,
}
#[derive(Debug)]
pub enum NavigationError {
    InvalidOptions(String),
    Content(String),
    Internal(String),
}
fn invalid_params(message: &str) -> NavigationError {
    NavigationError::InvalidOptions(message.into())
}
fn internal_error(message: String) -> NavigationError {
    NavigationError::Internal(message)
}
fn tool_error(message: impl Into<String>) -> Result<NavigationPage, NavigationError> {
    Err(NavigationError::Content(message.into()))
}
fn page(fields: Value, summary: String) -> NavigationPage {
    // A script keeps source text byte-for-byte; its user-facing metadata must
    // still be safe for a terminal and stay on one line.
    let summary =
        harnx_core::safety::sanitize_output_text(&summary).replace(['\n', '\r', '\t'], " ");
    NavigationPage { fields, summary }
}

/// Build a bounded outline page. Structured results account for JSON row/entry encoding.
pub fn outline(
    index: &Index,
    hit: bool,
    options: &NavigationOptions,
    structured: bool,
) -> Result<NavigationPage, NavigationError> {
    validate(options)?;
    if options.byte_offset.is_some() {
        return Err(invalid_params("byte_offset requires source selection"));
    }
    outline::read(index, hit, options, structured)
}
/// Read original bytes belonging to a unique section, symbol or data path.
pub fn select(
    source: &str,
    index: &Index,
    selector: &str,
    options: &NavigationOptions,
) -> Result<NavigationPage, NavigationError> {
    validate(options)?;
    if options.max_depth.is_some() || (options.byte_offset.is_some() && options.offset.is_some()) {
        return Err(invalid_params(
            "Selection cannot combine max_depth or both byte_offset and offset",
        ));
    }
    if source.len() > crate::MAX_SOURCE_BYTES
        || crate::snapshot(index.format, source) != index.snapshot
    {
        return Err(NavigationError::Content(
            "Source does not match structural index; request a new outline".into(),
        ));
    }
    selection::read(source, index, selector, options)
}
fn validate(options: &NavigationOptions) -> Result<(), NavigationError> {
    if [
        options.offset,
        options.limit,
        options.max_depth,
        options.max_output_bytes,
    ]
    .contains(&Some(0))
    {
        return Err(invalid_params(
            "offset, limit, max_depth and max_output_bytes must be positive",
        ));
    }
    Ok(())
}
fn entry_row(entry: &Entry) -> String {
    // JSON quoting keeps data paths (including empty keys and control characters)
    // on one row without changing the exact pointer stored in structured output.
    let qualified = if entry.qualified.is_empty() || entry.qualified.starts_with('/') {
        serde_json::to_string(&entry.qualified).unwrap_or_default()
    } else {
        entry.qualified.clone()
    };
    format!(
        "{} {} {} [{}:{}] {}\n",
        entry.id, entry.kind, qualified, entry.start_line, entry.end_line, entry.signature
    )
}
