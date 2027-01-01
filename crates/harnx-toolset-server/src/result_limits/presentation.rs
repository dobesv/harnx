//! Storage MIME choice, recovery hints and fitting a notice plus preview into
//! a serialized byte budget.

use std::sync::Arc;

use harnx_core::text_mime::is_text_mime_type;
use serde_json::Value;

use super::{
    preview::{detected_mime, preview, PreviewSource},
    serialized_len,
};
use crate::output_policy::{OutputPolicy, ResultShape};

const PLAIN: &str = "text/plain";
/// MIME types `attachment_read` can outline and `select` from.
const STRUCTURED: &[&str] = &[
    "application/json",
    "application/yaml",
    "application/x-yaml",
    "text/yaml",
    "application/x-ndjson",
    "application/ndjson",
    "application/jsonl",
    "application/x-jsonlines",
    "text/markdown",
];

/// The MIME type a text original is stored under, so `attachment_read` both
/// accepts it and resolves the same format the preview used.
pub fn text_mime(shape: ResultShape, declared: Option<&str>, text: &str) -> String {
    let fixed = match shape {
        ResultShape::Json => "application/json",
        ResultShape::Ndjson => "application/x-ndjson",
        ResultShape::Markdown => "text/markdown",
        ResultShape::Text | ResultShape::Raw => PLAIN,
        ResultShape::Auto => return auto_mime(declared, text),
    };
    fixed.to_owned()
}

fn auto_mime(declared: Option<&str>, text: &str) -> String {
    match declared {
        Some(mime) if !is_plain(mime) && is_text_mime_type(mime) => mime.to_owned(),
        Some(mime) if !is_plain(mime) => PLAIN.to_owned(),
        _ => detected_mime(text).unwrap_or(PLAIN).to_owned(),
    }
}

/// MIME type for raw bytes under the `raw` shape.
pub(super) fn raw_mime(bytes: &[u8]) -> &'static str {
    match std::str::from_utf8(bytes) {
        Ok(_) => PLAIN,
        Err(_) => "application/octet-stream",
    }
}

fn is_plain(mime: &str) -> bool {
    base_mime(mime) == PLAIN
}

/// Lowercase MIME type without parameters.
fn base_mime(mime: &str) -> String {
    let base = mime.split(';').next().unwrap_or_default();
    base.trim().to_ascii_lowercase()
}

/// The notice that heads an oversized result's preview. `subject` names what
/// was replaced (e.g. "Result part"); `url` is the stored original, or `None`
/// when it was not retained. Shared with runtime adopters (script tools) so
/// every bounded result words this the same way.
pub fn result_limit_notice(
    subject: &str,
    max_bytes: usize,
    size: usize,
    mime: &str,
    url: Option<&str>,
) -> String {
    let exceeded =
        format!("[{subject} exceeded the {max_bytes}-byte result limit ({size} bytes, {mime})");
    match url {
        Some(url) => {
            let hint = recovery_hint(url, mime);
            format!("{exceeded}. Original: {url}. {hint}]")
        }
        None => format!("{exceeded}; original not retained.]"),
    }
}

/// How to read a stored original back; only operations that work for `mime`.
pub fn recovery_hint(url: &str, mime: &str) -> String {
    let lower = base_mime(mime);
    if STRUCTURED.contains(&lower.as_str()) {
        return "Read it with attachment_read: view=outline, or select=<ID or path> for one part; grep for matching lines; offset/limit or byte_offset/byte_limit for ranges.".into();
    }
    if is_text_mime_type(mime) {
        return "Read it with attachment_read using grep, offset/limit (lines) or byte_offset/byte_limit.".into();
    }
    if lower.starts_with("image/") {
        return "attachment_read shows it as an image.".into();
    }
    format!("attachment_read can't show binary data; read /attachments/{url} from a bash script.")
}

/// Everything needed to fit a notice and preview into a serialized budget.
///
/// `wrap` turns the text body (notice, newline, preview) into the complete
/// candidate result; `budget` bounds that candidate's compact JSON
/// serialization, so envelope fields and escaping count against it. Public
/// so runtime adopters (script tools) present oversized output exactly the
/// way the wrappers do.
pub struct FitJob {
    pub source: Arc<str>,
    pub mime: String,
    pub policy: OutputPolicy,
    pub url: Option<String>,
    pub notice: String,
    pub budget: usize,
    /// Builds the candidate JSON for a text body.
    pub wrap: Box<dyn Fn(String) -> Value + Send>,
}

const FIT_ATTEMPTS: usize = 8;
/// Each retry shrinks the preview by at least 1/MIN_SHRINK of its budget.
const MIN_SHRINK: usize = 32;

impl FitJob {
    /// The largest candidate within `budget`, or `None` if even the notice
    /// alone doesn't fit. Runs off the async runtime: outlines may parse for
    /// up to about two seconds.
    pub async fn run(self) -> Option<Value> {
        tokio::task::spawn_blocking(move || self.fit(false))
            .await
            .unwrap_or_else(|error| {
                log::warn!("oversized tool result preview failed: {error}");
                None
            })
    }

    /// Fit a derived excerpt without inventing coordinates in the retained
    /// original. Recovery belongs in `notice`, not in window-local markers.
    pub(super) async fn run_derived(self) -> Option<Value> {
        tokio::task::spawn_blocking(move || self.fit(true))
            .await
            .unwrap_or_else(|error| {
                log::warn!("derived tool result preview failed: {error}");
                None
            })
    }

    fn fit(&self, derived: bool) -> Option<Value> {
        let minimal = (self.wrap)(self.notice.clone());
        let minimal_len = serialized_len(&minimal);
        if minimal_len > self.budget {
            return None;
        }
        if self.policy.shape == ResultShape::Raw {
            return Some(minimal);
        }
        let room = self.budget - minimal_len;
        let mut available = room;
        for _ in 0..FIT_ATTEMPTS {
            let candidate = (self.wrap)(format!(
                "{}\n{}",
                self.notice,
                self.preview(available, derived)
            ));
            let size = serialized_len(&candidate);
            if size <= self.budget {
                return Some(candidate);
            }
            // JSON escaping makes the serialized preview longer than its text
            // (up to six bytes per byte); scale down by the observed ratio.
            let used = size - minimal_len;
            let scaled = available * room / used;
            available = scaled.min(available.saturating_sub(1 + available / MIN_SHRINK));
        }
        Some(minimal)
    }

    fn preview(&self, budget: usize, derived: bool) -> String {
        if derived {
            return super::preview::derived_head_tail(&self.source, budget);
        }
        preview(
            &PreviewSource {
                text: &self.source,
                mime: &self.mime,
                policy: self.policy,
                url: self.url.as_deref(),
            },
            budget,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_mime_keeps_readable_declarations_and_detects_plain_text() {
        let json = r#"{"a": [1, 2, 3]}"#;
        assert_eq!(text_mime(ResultShape::Auto, None, json), "application/json");
        assert_eq!(
            text_mime(ResultShape::Auto, Some("text/plain; charset=utf-8"), json),
            "application/json"
        );
        assert_eq!(
            text_mime(ResultShape::Auto, Some("text/csv"), json),
            "text/csv"
        );
        for mime in [
            "application/javascript",
            "application/ld+json",
            "application/problem+json; charset=utf-8",
            "image/svg+xml",
        ] {
            assert_eq!(text_mime(ResultShape::Auto, Some(mime), json), mime);
        }
        // Not a MIME type, so the text can't be stored under it.
        assert_eq!(
            text_mime(ResultShape::Auto, Some("+json"), json),
            "text/plain"
        );
        assert_eq!(
            text_mime(ResultShape::Auto, Some("application/x-custom"), "x"),
            "text/plain"
        );
        assert_eq!(
            text_mime(ResultShape::Auto, None, "plain words"),
            "text/plain"
        );
        assert_eq!(text_mime(ResultShape::Raw, None, json), "text/plain");
        assert_eq!(
            text_mime(ResultShape::Ndjson, None, json),
            "application/x-ndjson"
        );
    }

    #[test]
    fn hints_only_name_operations_the_mime_supports() {
        let url = "cid:media:a/b/c";
        assert!(recovery_hint(url, "application/json").contains("select="));
        for mime in [
            "text/plain",
            "application/javascript",
            "application/ld+json",
            "image/svg+xml",
        ] {
            let text = recovery_hint(url, mime);
            assert!(
                text.contains("grep") && !text.contains("select") && !text.contains("image"),
                "{mime}: {text}"
            );
        }
        assert!(recovery_hint(url, "image/png").contains("as an image"));
        let binary = recovery_hint(url, "application/octet-stream");
        assert!(binary.contains("/attachments/cid:media:a/b/c"), "{binary}");
        assert!(!binary.contains("grep"), "{binary}");
        assert_eq!(raw_mime(&[0xff, 0xfe]), "application/octet-stream");
        assert_eq!(raw_mime(b"ok"), "text/plain");
    }
}
