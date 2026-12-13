//! Model selection is independent of the serialized response policy. Keep the
//! transformed source intact until the shared presenter has retained it.

use harnx_core::{
    cid_url::SessionRef,
    safety::{sanitize_output_text, truncate_output},
};
use harnx_toolset_server::result_limits::{ResultLimits, TextExcerpt};
use serde_json::{json, Value};

use crate::{server::FetchParams, toolset::output_mime};

struct Selection {
    text: String,
    notice: Option<String>,
    continuation: Option<String>,
}

impl Selection {
    fn new(original: &str, params: &FetchParams, json: bool) -> Self {
        let (window, character_cut) = params.compatibility_window(original);
        let sanitized = sanitize_output_text(&window);
        let mut text = truncate_output(&window, &params.truncation_opts());
        let display_cut = text != sanitized;
        // Legacy markers have a minimum size. A tiny caller cap need not
        // accommodate a marker: the separate policy-bounded notice explains it.
        if text.len() > params.truncation_opts().max_output_bytes.max(1) {
            text.clear();
        }
        let omitted = character_cut || display_cut;
        let notice = omitted.then(|| {
            let mut notice = "Selection omitted source content (max_length/start_index or line/excerpt-byte limits). ".to_owned();
            if json {
                notice.push_str("Selected JSON is a preview, not necessarily valid JSON. ");
            }
            notice
        });
        let total = original.chars().count();
        let end = params.start_index.unwrap_or(0).min(total) + window.chars().count();
        let continuation = (omitted && !display_cut && end < total).then(|| {
            format!("Use start_index={end} to continue in the original source ({remaining} more characters).", remaining = total - end)
        });
        Self {
            text,
            notice,
            continuation,
        }
    }
}

pub(crate) async fn present(
    limits: &ResultLimits,
    tool: &str,
    original: &str,
    params: &FetchParams,
    session: Option<&SessionRef>,
) -> Value {
    let selected = Selection::new(original, params, tool == "fetch_json");
    let result = json!({"content": [{"type": "text", "text": selected.text}], "isError": false});
    let cap = limits.policies().for_tool(tool).max_bytes;
    if selected.notice.is_none() && result.to_string().len() <= cap {
        return result;
    }
    limits
        .preview_tool_excerpt(
            tool,
            TextExcerpt {
                original,
                text: &selected.text,
                selection: selected.notice.as_deref(),
                continuation: selected.continuation.as_deref(),
            },
            output_mime(tool),
            session,
        )
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn continuation_uses_original_characters_not_sanitized_length() {
        let params = FetchParams {
            max_length: Some(5),
            ..Default::default()
        };
        let selection = Selection::new("a\u{fffd}\u{1}ébSUFFIX", &params, false);
        assert_eq!(selection.text, "aéb");
        assert!(selection.continuation.unwrap().contains("start_index=5"));
        let cut = Selection::new(
            "a\u{fffd}\u{1}ébSUFFIX",
            &FetchParams {
                max_output_bytes: Some(1),
                ..params
            },
            false,
        );
        assert!(cut.continuation.is_none());
    }

    #[test]
    fn eof_and_head_tail_have_no_false_continuation() {
        for start in [6, 99] {
            let selected = Selection::new(
                "abcdef",
                &FetchParams {
                    start_index: Some(start),
                    ..Default::default()
                },
                false,
            );
            assert!(selected.text.is_empty());
            assert!(selected.notice.is_some());
            assert!(selected.continuation.is_none());
        }
        let selected = Selection::new(
            "a\nb\nc\nd\n",
            &FetchParams {
                head_lines: Some(1),
                tail_lines: Some(1),
                ..Default::default()
            },
            false,
        );
        assert!(selected.notice.is_some());
        assert!(selected.continuation.is_none());
    }
}
