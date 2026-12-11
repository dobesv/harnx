//! Attachment tool handlers.
//!
//! Implements `attachment_read` and `attachment_create` operations over NATS.

use anyhow::{Context, Result};
use harnx_blob_store::{media::AttachmentsBucket, media_cid_url, put_media, resolve};
use harnx_core::cid_url::CidUrl;
use harnx_core::crypto::hex_encode;
use harnx_core::safety::{format_size, truncate_output, TruncateOpts};
use harnx_toolset_server::content::WithAudience;
use rmcp::model::{CallToolResult, ContentBlock, Role};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::script_result::{script_byte_page, script_create_result, script_line_page, ResultStyle};

const MAX_ATTACHMENT_BYTES: usize = 5 * 1024 * 1024; // 5 MiB

/// Default byte limit when byte_offset is provided without byte_limit.
/// This prevents unbounded reads while still allowing reasonably large pages.
pub(crate) const DEFAULT_BYTE_LIMIT: usize = harnx_core::safety::DEFAULT_MAX_BYTES;

/// Image MIME types that return as image content blocks.
const IMAGE_MIME_TYPES: &[&str] = &["image/png", "image/jpeg", "image/gif", "image/webp"];

/// Text-like MIME types that return as truncated text.
const TEXT_MIME_TYPES: &[&str] = &[
    "text/plain",
    "text/markdown",
    "text/html",
    "text/csv",
    "text/yaml",
    "application/json",
    "application/typescript",
    "application/x-rust",
    "application/x-python",
    "application/xml",
    "application/yaml",
    "application/x-yaml",
    "application/x-ndjson",
    "application/ndjson",
    "application/jsonl",
    "application/x-jsonlines",
];

/// Parameters for `attachment_read`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct AttachmentReadParams {
    /// The cid: URL to read.
    pub url: String,
    #[serde(default)]
    pub on_overflow: Option<harnx_structure::overflow::OverflowMode>,
    /// Read content (default) or a structural outline.
    #[serde(default)]
    pub view: Option<AttachmentView>,
    /// Section/symbol/data pointer or content-bound outline ID.
    #[serde(default)]
    pub select: Option<String>,
    /// Explicit parser language for text with insufficient MIME metadata.
    #[serde(default)]
    pub language: Option<String>,
    /// Maximum outline nesting depth.
    #[serde(default)]
    pub max_depth: Option<usize>,
    /// Start reading at this line number (1-indexed).
    #[serde(default)]
    pub offset: Option<usize>,
    /// Maximum number of lines to return from offset.
    #[serde(default)]
    pub limit: Option<usize>,
    /// Return only the first N lines.
    #[serde(default)]
    pub head_lines: Option<usize>,
    /// Return only the last N lines.
    #[serde(default)]
    pub tail_lines: Option<usize>,
    /// Maximum output bytes (applies after line selection).
    #[serde(default)]
    pub max_output_bytes: Option<usize>,
    /// Filter lines by regex pattern.
    #[serde(default)]
    pub grep: Option<String>,
    /// Zero-based byte offset to start reading.
    /// Cannot be used with line selectors (offset, limit, head_lines, tail_lines, grep).
    #[serde(default)]
    pub byte_offset: Option<usize>,
    /// Maximum number of bytes to return from byte_offset.
    /// Cannot be used with line selectors.
    /// Defaults to 128 KiB when byte_offset is provided without byte_limit.
    #[serde(default)]
    pub byte_limit: Option<usize>,
}

/// The default read returns content; outlines are opt-in.
#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentView {
    Content,
    Outline,
}

impl AttachmentReadParams {
    pub(crate) fn is_structural(&self) -> bool {
        self.view == Some(AttachmentView::Outline) || self.select.is_some()
    }
}

/// Check if any line-based selectors are used.
fn has_line_selectors(params: &AttachmentReadParams) -> bool {
    params.offset.is_some()
        || params.limit.is_some()
        || params.head_lines.is_some()
        || params.tail_lines.is_some()
        || params.grep.is_some()
}

/// Check if any byte-based selectors are used.
fn has_byte_selectors(params: &AttachmentReadParams) -> bool {
    params.byte_offset.is_some() || params.byte_limit.is_some()
}

/// Parameters for `attachment_create`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct AttachmentCreateParams {
    /// The content to store.
    pub content: String,
    /// MIME type of the content.
    pub mime_type: String,
    /// Content encoding: utf-8 (default) or base64.
    #[serde(default)]
    pub encoding: Option<String>,
}

/// Read an attachment or rendered plan from NATS-backed storage.
pub async fn attachment_read(
    jetstream: &async_nats::jetstream::Context,
    params: AttachmentReadParams,
    style: ResultStyle,
) -> Result<CallToolResult> {
    // Check for conflicting selectors
    let has_line = has_line_selectors(&params);
    let has_byte = has_byte_selectors(&params);
    if !params.is_structural() && has_line && has_byte {
        return Ok(CallToolResult::error(vec![ContentBlock::text(
            "cannot combine line selectors (offset, limit, head_lines, tail_lines, grep) with byte selectors (byte_offset, byte_limit)"
        )]));
    }

    let overflow = match crate::overflow::policy(&params, style) {
        Ok(mode) => mode,
        Err(message) => return Ok(CallToolResult::error(vec![ContentBlock::text(message)])),
    };
    if let Err(message) = crate::structural_read::validate_request(&params) {
        return Ok(CallToolResult::error(vec![ContentBlock::text(message)]));
    }

    let url = CidUrl::parse(&params.url).context("parse cid: URL")?;
    let resolved = match if params.is_structural() {
        harnx_blob_store::resolve_bounded(jetstream, &url, harnx_structure::MAX_SOURCE_BYTES).await
    } else {
        resolve(jetstream, &url).await
    } {
        Ok(resolved) => resolved,
        Err(error) => {
            return Ok(CallToolResult::error(vec![ContentBlock::text(
                error.to_string(),
            )]));
        }
    };

    if params.is_structural() {
        return crate::structural_read::read(resolved, &params, style).await;
    }
    if let Some(result) = crate::overflow::read(&resolved, &params, overflow).await {
        return Ok(result);
    }
    content_attachment_result(resolved, params, style)
}

fn content_attachment_result(
    resolved: harnx_blob_store::ResolvedBlob,
    params: AttachmentReadParams,
    style: ResultStyle,
) -> Result<CallToolResult> {
    let normalized_mime = normalize_mime_base(&resolved.mime_type);
    let has_byte = has_byte_selectors(&params);
    if IMAGE_MIME_TYPES.iter().any(|mime| normalized_mime == *mime) {
        let data =
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &resolved.bytes);
        let result = CallToolResult::success(vec![ContentBlock::image(data, resolved.mime_type)]);
        if params.on_overflow == Some(harnx_structure::overflow::OverflowMode::Error) {
            let cap = params
                .max_output_bytes
                .unwrap_or(TruncateOpts::default().max_output_bytes);
            if serde_json::to_vec(&result).map_or(true, |bytes| bytes.len() > cap) {
                return Ok(CallToolResult::error(vec![ContentBlock::text(
                    harnx_structure::overflow::error_message(
                        params.max_output_bytes,
                        cap,
                        "selected image response exceeds byte budget",
                    ),
                )]));
            }
        }
        return Ok(result);
    }
    if is_text_mime(&normalized_mime) {
        // Dispatch to byte paging if byte selectors present, else line-based
        if has_byte {
            return byte_text_attachment_result(
                resolved.bytes,
                params,
                resolved.mime_type.clone(),
                style,
            );
        }
        return text_attachment_result(resolved.bytes, params, resolved.mime_type.clone(), style);
    }
    Ok(binary_attachment_error(
        &resolved.mime_type,
        resolved.bytes.len(),
    ))
}

/// Normalize MIME type by extracting base type (before any parameters like charset).
pub(crate) fn normalize_mime_base(mime: &str) -> String {
    mime.split(';')
        .next()
        .map(|s| s.trim().to_lowercase())
        .unwrap_or_else(|| mime.to_lowercase())
}

fn binary_attachment_error(mime_type: &str, byte_count: usize) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(format!(
        "cannot display binary content of type {} ({} bytes). image types are supported; other binary content cannot be displayed.",
        mime_type,
        format_size(byte_count)
    ))])
}

/// Byte offsets and metadata for a single contiguous text page.
pub(crate) struct BytePage {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) total: usize,
}

impl BytePage {
    pub(crate) fn new(bytes: &[u8], params: &AttachmentReadParams) -> Result<Self, String> {
        let total = bytes.len();
        let start = params.byte_offset.unwrap_or(0).min(total);
        if !is_char_start(bytes, start) {
            return Err(format!(
                "byte_offset {} is not at a valid UTF-8 character boundary; next valid offset is {}",
                start, find_next_char_boundary(bytes, start)
            ));
        }
        let limit = params.byte_limit.unwrap_or(DEFAULT_BYTE_LIMIT);
        if limit == 0 {
            return Err("byte_limit must be greater than zero".to_string());
        }
        let proposed_end = start.saturating_add(limit).min(total);
        let mut end = find_prev_char_boundary(bytes, proposed_end);
        // A tiny limit must still return one complete character, never a stalled page.
        if end <= start && start < total {
            end = find_next_char_boundary(bytes, start + 1);
        }
        Ok(Self { start, end, total })
    }

    fn result(&self, text: &str, url: &str) -> CallToolResult {
        CallToolResult::success(vec![
            ContentBlock::text(text).with_audience(vec![Role::Assistant]),
            ContentBlock::text(self.summary(url)).with_audience(vec![Role::User]),
        ])
    }

    pub(crate) fn summary(&self, url: &str) -> String {
        let continuation = if self.end < self.total {
            format!("next_byte_offset: {}", self.end)
        } else {
            "end_of_content: true".to_string()
        };
        format!(
            "Read {} bytes (offset {} to {}/{}) from {} | {}",
            self.end - self.start,
            self.start,
            self.end,
            self.total,
            url,
            continuation
        )
    }
}

fn byte_text_attachment_result(
    bytes: Vec<u8>,
    params: AttachmentReadParams,
    mime_type: String,
    style: ResultStyle,
) -> Result<CallToolResult> {
    let result = BytePage::new(&bytes, &params).and_then(|page| {
        if params.on_overflow == Some(harnx_structure::overflow::OverflowMode::Error) {
            let cap = params.max_output_bytes.unwrap_or(TruncateOpts::default().max_output_bytes);
            let requested_end = params.byte_limit.map_or(bytes.len(), |limit| page.start.saturating_add(limit).min(bytes.len()));
            if (params.byte_limit.is_none() && page.end < requested_end) || page.end - page.start > cap {
                return Err(harnx_structure::overflow::error_message(params.max_output_bytes, cap,
                    "requested attachment byte window exceeds byte budget or default byte-page limit; set byte_limit explicitly"));
            }
        }
        // Boundary scans don't validate stored bytes. Both normal and tiny pages
        // must decode here so malformed blobs return tool errors, not panics.
        let text = std::str::from_utf8(&bytes[page.start..page.end]).map_err(|error| {
            format!(
                "invalid UTF-8 sequence at byte boundaries {}..{}: {}",
                page.start, page.end, error
            )
        })?;
        Ok(match style {
            ResultStyle::Model => page.result(text, &params.url),
            ResultStyle::Script => script_byte_page(&page, text, &params.url, &mime_type),
        })
    });
    Ok(result.unwrap_or_else(|error| CallToolResult::error(vec![ContentBlock::text(error)])))
}

fn find_next_char_boundary(bytes: &[u8], pos: usize) -> usize {
    let mut boundary = pos.min(bytes.len());
    while !is_char_start(bytes, boundary) {
        boundary += 1;
    }
    boundary
}

fn find_prev_char_boundary(bytes: &[u8], pos: usize) -> usize {
    let mut boundary = pos.min(bytes.len());
    while boundary > 0 && !is_char_start(bytes, boundary) {
        boundary -= 1;
    }
    boundary
}

fn is_char_start(bytes: &[u8], pos: usize) -> bool {
    bytes
        .get(pos)
        .is_none_or(|byte| !(0x80..0xC0).contains(byte))
}

fn text_attachment_result(
    bytes: Vec<u8>,
    params: AttachmentReadParams,
    mime_type: String,
    style: ResultStyle,
) -> Result<CallToolResult> {
    let byte_count = bytes.len();
    let text = String::from_utf8(bytes).context("decode text content as UTF-8")?;
    let summary = format!("Read {} bytes from {}", format_size(byte_count), params.url);
    if params.on_overflow == Some(harnx_structure::overflow::OverflowMode::Error)
        && style == ResultStyle::Model
    {
        let clean = harnx_core::safety::sanitize_output_text(&text);
        let result = script_line_page(&clean, &params, &mime_type, summary.clone());
        if result.is_error == Some(true) {
            return Ok(result);
        }
        let selected = result
            .structured_content
            .as_ref()
            .and_then(|v| v["text"].as_str())
            .unwrap_or_default();
        return Ok(CallToolResult::success(vec![
            ContentBlock::text(selected).with_audience(vec![Role::Assistant]),
            ContentBlock::text(summary).with_audience(vec![Role::User]),
        ]));
    }
    match style {
        ResultStyle::Model => model_line_result(text, &params, summary),
        // A script gets clean text: no in-band truncation markers, no silent
        // head/tail window defaults. Cut-off output becomes stderr notes with
        // the continuation to pass next.
        ResultStyle::Script => Ok(script_line_page(&text, &params, &mime_type, summary)),
    }
}

/// The model-facing line result: control characters sanitized, truncation
/// notices embedded in the text, and a summary the model does not see.
fn model_line_result(
    text: String,
    params: &AttachmentReadParams,
    summary: String,
) -> Result<CallToolResult> {
    let default = TruncateOpts::default();
    let opts = TruncateOpts {
        offset: params.offset.or(default.offset),
        limit: params.limit.or(default.limit),
        head_lines: params.head_lines.unwrap_or(default.head_lines),
        tail_lines: params.tail_lines.unwrap_or(default.tail_lines),
        max_output_bytes: params.max_output_bytes.unwrap_or(default.max_output_bytes),
        ..default
    };
    let truncated = if let Some(ref pattern) = params.grep {
        filter_and_truncate(&text, pattern, &opts)
    } else {
        truncate_output(&text, &opts)
    };
    Ok(CallToolResult::success(vec![
        ContentBlock::text(truncated).with_audience(vec![Role::Assistant]),
        ContentBlock::text(summary).with_audience(vec![Role::User]),
    ]))
}

fn decode_attachment_content(content: String, encoding: Option<&str>) -> Result<Vec<u8>, String> {
    // This is a handler allocation limit, not a transport guarantee: the complete
    // base64 JSON request must first fit the broker's max_payload (default 1 MiB).
    // Bound decoder allocation before decoding. The final base64 quantum can
    // still exceed the decoded limit, which attachment_create checks separately.
    if encoding == Some("base64") && content.len() > MAX_ATTACHMENT_BYTES.div_ceil(3) * 4 {
        return Err(format!(
            "attachment payload too large: base64 content exceeds {} encoded bytes (5 MB decoded limit)",
            MAX_ATTACHMENT_BYTES.div_ceil(3) * 4
        ));
    }
    match encoding.unwrap_or("utf-8") {
        "utf-8" => Ok(content.into_bytes()),
        "base64" => base64::Engine::decode(&base64::engine::general_purpose::STANDARD, &content)
            .map_err(|error| format!("invalid base64 attachment content: {error}")),
        encoding => Err(format!(
            "unsupported attachment encoding '{encoding}'; expected 'utf-8' or 'base64'"
        )),
    }
}

/// Create a text or base64-encoded binary attachment in NATS object store.
pub async fn attachment_create(
    store: &AttachmentsBucket,
    caller_session: Option<&harnx_toolset::SessionRef>,
    params: AttachmentCreateParams,
    style: ResultStyle,
) -> Result<CallToolResult> {
    let bytes = match decode_attachment_content(params.content, params.encoding.as_deref()) {
        Ok(bytes) => bytes,
        Err(message) => return Ok(CallToolResult::error(vec![ContentBlock::text(message)])),
    };

    if bytes.len() > MAX_ATTACHMENT_BYTES {
        return Ok(CallToolResult::error(vec![ContentBlock::text(format!(
            "attachment payload too large: {} bytes exceeds the 5 MB limit",
            bytes.len()
        ))]));
    }

    // Validate caller session
    let caller = match caller_session {
        Some(s) => s,
        None => {
            return Ok(CallToolResult::error(vec![ContentBlock::text(
                "caller session identity required to create attachments",
            )]));
        }
    };

    if let Some(error) =
        attachment_mime_error(params.encoding.as_deref(), &params.mime_type, &bytes)
    {
        return Ok(error);
    }

    // Compute SHA256 hash
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    let hash_bytes = hasher.finalize();
    let hash = hex_encode(&hash_bytes);

    // Convert to harnx_core::cid_url::SessionRef
    let core_session =
        harnx_core::cid_url::SessionRef::new(caller.agent.clone(), caller.session_id.clone())
            .context("invalid session reference")?;

    // Build the CID URL
    let url = media_cid_url(&core_session, &hash);

    // Store in object store
    put_media(store, &url, &bytes, &params.mime_type)
        .await
        .context("store attachment")?;

    Ok(create_success_result(
        &url.to_string(),
        &params.mime_type,
        style,
    ))
}

/// Reject content the store must not hold: non-text MIME types in utf-8
/// mode, and text MIME types whose bytes are not valid UTF-8
/// (`attachment_read` decodes text as UTF-8, whatever the charset says).
fn attachment_mime_error(
    encoding: Option<&str>,
    mime_type: &str,
    bytes: &[u8],
) -> Option<CallToolResult> {
    if encoding.unwrap_or("utf-8") == "utf-8" && !is_text_mime(mime_type) {
        return Some(CallToolResult::error(vec![ContentBlock::text(format!(
            "attachment_create only accepts text MIME types; got {}",
            mime_type
        ))]));
    }
    if is_text_mime(&normalize_mime_base(mime_type)) && std::str::from_utf8(bytes).is_err() {
        return Some(CallToolResult::error(vec![ContentBlock::text(format!(
            "attachment_create text MIME types require UTF-8 content; got {}",
            mime_type
        ))]));
    }
    None
}

/// The create success result: a model round gets the confirmation text plus
/// a resource link; a script gets the URL as structured fields so it never
/// parses the line.
fn create_success_result(url: &str, mime_type: &str, style: ResultStyle) -> CallToolResult {
    match style {
        ResultStyle::Script => script_create_result(url, mime_type),
        ResultStyle::Model => {
            let resource = rmcp::model::Resource::new(url, "attachment").with_mime_type(mime_type);
            CallToolResult::success(vec![
                ContentBlock::text(format!("Created attachment: {}", url)),
                ContentBlock::resource_link(resource),
            ])
        }
    }
}

/// Check if a MIME type is text-like (suitable for text/block output).
pub(crate) fn is_text_mime(mime: &str) -> bool {
    let lower = mime.to_lowercase();
    lower.starts_with("text/") || TEXT_MIME_TYPES.iter().any(|t| lower == *t)
}

/// Filter lines by regex pattern and truncate.
fn filter_and_truncate(text: &str, pattern: &str, opts: &TruncateOpts) -> String {
    use fancy_regex::Regex;
    let re = match Regex::new(pattern) {
        Ok(r) => r,
        Err(_) => {
            // Invalid regex, truncate directly
            return truncate_output(text, opts);
        }
    };

    let filtered: Vec<&str> = text
        .lines()
        .filter(|line| re.is_match(line).unwrap_or(false))
        .collect();
    let joined = filtered.join("\n");
    truncate_output(&joined, opts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn text_mime_detection() {
        for (mime, expected) in [
            ("text/plain", true),
            ("text/markdown", true),
            ("application/json", true),
            ("APPLICATION/JSON", true),
            ("application/yaml", true),
            ("application/x-yaml", true),
            ("image/png", false),
            ("application/octet-stream", false),
        ] {
            assert_eq!(is_text_mime(mime), expected, "{mime}");
        }
    }

    #[test]
    fn image_mime_detection() {
        for mime in ["image/png", "image/jpeg", "image/gif", "image/webp"] {
            assert!(IMAGE_MIME_TYPES.contains(&mime), "{mime}");
        }
    }

    #[test]
    fn normalize_mime_base_strips_params() {
        for (mime, expected) in [
            ("text/plain; charset=utf-8", "text/plain"),
            ("application/json; charset=utf-8", "application/json"),
            ("text/plain", "text/plain"),
            ("TEXT/PLAIN", "text/plain"),
            (" Application/X-Yaml ; charset=utf-8", "application/x-yaml"),
            ("application/yaml; charset=utf-8", "application/yaml"),
        ] {
            assert_eq!(normalize_mime_base(mime), expected);
            assert!(is_text_mime(&normalize_mime_base(mime)), "{mime}");
        }
    }

    fn assert_boundaries(bytes: &[u8], cases: &[(usize, usize)], forward: bool) {
        for &(position, expected) in cases {
            let actual = if forward {
                find_next_char_boundary(bytes, position)
            } else {
                find_prev_char_boundary(bytes, position)
            };
            assert_eq!(actual, expected, "boundary at {position}");
        }
    }

    #[test]
    fn find_utf8_char_end_handles_ascii() {
        assert_boundaries(b"hello world", &[(5, 5), (0, 0), (11, 11)], false);
    }

    #[test]
    fn find_utf8_char_end_handles_multibyte() {
        assert_boundaries(
            "héllo".as_bytes(),
            &[(0, 0), (1, 1), (2, 1), (3, 3), (100, 6)],
            false,
        );
    }

    #[test]
    fn find_utf8_char_end_handles_truncated_multibyte() {
        assert_boundaries(
            "日本語".as_bytes(),
            &[(0, 0), (3, 3), (4, 3), (6, 6), (7, 6), (9, 9)],
            false,
        );
    }

    #[test]
    fn find_next_char_boundary_finds_forward() {
        assert_boundaries(
            "日本語".as_bytes(),
            &[(1, 3), (2, 3), (4, 6), (5, 6), (9, 9)],
            true,
        );
    }

    #[test]
    fn find_prev_char_boundary_backs_up() {
        assert_boundaries(
            "日本語".as_bytes(),
            &[(1, 0), (2, 0), (3, 3), (4, 3), (5, 3)],
            false,
        );
    }

    #[test]
    fn find_char_end_from_start_returns_char_width() {
        assert_boundaries("日本語".as_bytes(), &[(1, 3), (4, 6), (7, 9)], true);
        assert_boundaries(b"hello", &[(1, 1), (2, 2)], true);
    }

    #[test]
    fn has_line_selectors_detects_line_params() {
        assert_selectors(
            &["offset", "limit", "head_lines", "tail_lines", "grep"],
            true,
        );
    }

    #[test]
    fn has_byte_selectors_detects_byte_params() {
        assert_selectors(&["byte_offset", "byte_limit"], false);
    }

    fn assert_selectors(selectors: &[&str], line_mode: bool) {
        let empty = json!({ "url": "test" });
        let params = serde_json::from_value(empty.clone()).unwrap();
        assert!(!has_line_selectors(&params) && !has_byte_selectors(&params));
        for selector in selectors {
            let mut value = empty.clone();
            value[selector] = if *selector == "grep" {
                json!("test")
            } else {
                json!(1)
            };
            let params = serde_json::from_value(value).unwrap();
            assert_eq!(has_line_selectors(&params), line_mode, "{selector}");
            assert_eq!(has_byte_selectors(&params), !line_mode, "{selector}");
        }
    }

    #[test]
    fn byte_paging_default_limit_is_128_kib() {
        assert_eq!(DEFAULT_BYTE_LIMIT, 131_072);
        let bytes = vec![b'x'; DEFAULT_BYTE_LIMIT + 1];
        let params = serde_json::from_value(json!({"url": "test", "byte_offset": 0})).unwrap();
        let page = BytePage::new(&bytes, &params).unwrap();
        assert_eq!((page.start, page.end), (0, DEFAULT_BYTE_LIMIT));
    }

    #[test]
    fn byte_paging_rejects_invalid_offset() {
        let params = serde_json::from_value(json!({"url": "test", "byte_offset": 1})).unwrap();
        let error = BytePage::new("日本語".as_bytes(), &params).err().unwrap();
        assert!(error.contains("next valid offset is 3"));
    }

    #[test]
    fn byte_paging_handles_page_boundary_correctly() {
        let bytes = "日本語".as_bytes();
        let params = serde_json::from_value(json!({"url": "test", "byte_limit": 4})).unwrap();
        let page = BytePage::new(bytes, &params).unwrap();
        assert_eq!(bytes.len(), 9);
        assert_eq!(page.end, 3);
        assert_eq!(
            std::str::from_utf8(&bytes[page.start..page.end]).unwrap(),
            "日"
        );
    }

    #[test]
    fn is_char_start_detects_boundaries() {
        for position in 0..=9 {
            assert_eq!(
                is_char_start("日本語".as_bytes(), position),
                position % 3 == 0
            );
        }
    }

    #[test]
    fn byte_pages_reject_malformed_sequences_without_panicking() {
        for bytes in [
            vec![0xE0, 0x80, 0x00],
            vec![0xF0, 0x9F],
            vec![0xFF],
            vec![0xC0, 0x80],
        ] {
            for limit in [1, 2, 4] {
                for style in [ResultStyle::Model, ResultStyle::Script] {
                    let params: AttachmentReadParams =
                        serde_json::from_value(json!({"url": "test", "byte_limit": limit}))
                            .unwrap();
                    let result = byte_text_attachment_result(
                        bytes.clone(),
                        params,
                        "text/plain".into(),
                        style,
                    )
                    .unwrap();
                    assert_eq!(
                        result.is_error,
                        Some(true),
                        "bytes {bytes:?}, limit {limit}, style {style:?}"
                    );
                }
            }
        }
    }
}
