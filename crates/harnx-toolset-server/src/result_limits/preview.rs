//! Bounded previews of oversized text. With the `structured-preview` feature
//! this is `harnx_structure::overflow::preview` (outlines with IDs and paths
//! when the original is retained); otherwise, and for `outline=false` or the
//! `text` shape, a head/tail preview naming the omitted byte range.

use crate::output_policy::{OutputPolicy, ResultShape};

/// What to preview and where its original can be read back.
pub(super) struct PreviewSource<'a> {
    pub text: &'a str,
    /// MIME type the original is (or would have been) stored as.
    #[cfg_attr(not(feature = "structured-preview"), allow(dead_code))]
    pub mime: &'a str,
    pub policy: OutputPolicy,
    /// Stored original; `None` means not retained.
    pub url: Option<&'a str>,
}

/// A preview of at most `budget` UTF-8 bytes.
pub(super) fn preview(source: &PreviewSource<'_>, budget: usize) -> String {
    let structured = source.policy.outline && !matches!(source.policy.shape, ResultShape::Text);
    match structured {
        true => structured_preview(source, budget),
        false => head_tail(source.text, budget, source.url),
    }
}

#[cfg(feature = "structured-preview")]
fn structured_preview(source: &PreviewSource<'_>, budget: usize) -> String {
    use harnx_structure::{overflow, FormatHint};
    // `mime` already reflects the policy shape where the shape applies; an
    // aggregate summary is JSON whatever the shape says.
    let hint = FormatHint {
        language: None,
        mime: Some(source.mime),
        path: None,
    };
    let args = serde_json::json!({ "url": source.url });
    let recover = source.url.map(|_| overflow::Recovery {
        tool: "attachment_read",
        args: &args,
    });
    overflow::preview(source.text, &hint, budget, recover.as_ref())
}

#[cfg(not(feature = "structured-preview"))]
fn structured_preview(source: &PreviewSource<'_>, budget: usize) -> String {
    head_tail(source.text, budget, source.url)
}

/// MIME type a structural reader would give `text` when nothing more specific
/// is declared; `None` for plain text.
pub(super) fn detected_mime(text: &str) -> Option<&'static str> {
    structural_mime(text).or_else(|| json_document(text))
}

#[cfg(feature = "structured-preview")]
fn structural_mime(text: &str) -> Option<&'static str> {
    use harnx_structure::Format;
    match harnx_structure::detect(text)? {
        format @ (Format::Json | Format::Yaml | Format::Ndjson | Format::Markdown) => {
            Some(format.mime_type())
        }
        _ => None,
    }
}

#[cfg(not(feature = "structured-preview"))]
fn structural_mime(_text: &str) -> Option<&'static str> {
    None
}

/// One complete JSON object or array, at any size.
fn json_document(text: &str) -> Option<&'static str> {
    let trimmed = text.trim_start();
    let container = trimmed.starts_with('{') || trimmed.starts_with('[');
    let parses = || serde_json::from_str::<serde::de::IgnoredAny>(text).is_ok();
    (container && parses()).then_some("application/json")
}

/// Keep both ends of `text` within `budget` bytes, naming the omitted range.
pub(super) fn head_tail(text: &str, budget: usize, url: Option<&str>) -> String {
    if text.len() <= budget {
        return text.to_owned();
    }
    fit_head_tail(text, budget, |start, end| {
        omitted(text.len(), start, end, url)
    })
}

/// These byte ranges describe only the displayed excerpt, never its original.
pub(super) fn derived_head_tail(text: &str, budget: usize) -> String {
    fit_head_tail(text, budget, |start, end| {
        format!("\n[… excerpt-local bytes {start}:{end} omitted from this preview]\n")
    })
}

fn fit_head_tail(text: &str, budget: usize, marker: impl Fn(usize, usize) -> String) -> String {
    if text.len() <= budget {
        return text.to_owned();
    }
    // Widest marker: every number at its largest width.
    let reserve = marker(text.len(), text.len()).len() + text.len().to_string().len();
    if reserve >= budget {
        return clip(marker(0, text.len()).trim().to_owned(), budget);
    }
    let keep = budget - reserve;
    let head = floor_boundary(text, keep / 2);
    let tail = ceil_boundary(text, text.len() - (keep - head));
    format!("{}{}{}", &text[..head], marker(head, tail), &text[tail..])
}

fn omitted(len: usize, start: usize, end: usize, url: Option<&str>) -> String {
    let range = format!("bytes {start}:{end} of {len} omitted");
    match url {
        Some(url) => {
            let args =
                serde_json::json!({"url": url, "byte_offset": start, "byte_limit": end - start});
            format!("\n[… {range}; read them with attachment_read {args}]\n")
        }
        None => format!("\n[… {range}; original not retained]\n"),
    }
}

fn floor_boundary(text: &str, mut index: usize) -> usize {
    index = index.min(text.len());
    while !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

fn ceil_boundary(text: &str, mut index: usize) -> usize {
    while !text.is_char_boundary(index) {
        index += 1;
    }
    index
}

fn clip(mut text: String, budget: usize) -> String {
    text.truncate(floor_boundary(&text, budget));
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn head_tail_stays_within_budget_and_names_the_range() {
        let text = "a😀b\n".repeat(5000);
        for budget in [0, 10, 80, 200, 1000, 4096] {
            for url in [None, Some("cid:media:x/y/z")] {
                let preview = head_tail(&text, budget, url);
                assert!(preview.len() <= budget, "{budget}: {}", preview.len());
            }
        }
        let preview = head_tail(&text, 1000, Some("cid:media:x/y/z"));
        assert!(preview.contains("\"byte_offset\""), "{preview}");
        assert!(head_tail(&text, 1000, None).contains("original not retained"));
    }
}
