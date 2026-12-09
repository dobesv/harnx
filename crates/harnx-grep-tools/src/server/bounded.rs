//! The result cap on `grep_query`.
//!
//! grep.app reports are small in practice, but nothing bounds how many
//! repositories or files one page names. A report over [`MAX_RESULT_BYTES`]
//! becomes a head/tail preview of its pretty text with a hint to narrow the
//! query. Nothing is stored: rerunning a narrower search is the way to see the
//! rest.

use harnx_toolset_server::output_policy::{OutputPolicy, ResultShape};
use harnx_toolset_server::result_limits::{result_limit_notice, FitJob, DEFAULT_MAX_RESULT_BYTES};
use rmcp::model::{CallToolResult, ContentBlock};
use serde_json::Value;

/// Compact serialized bytes allowed in one `grep_query` result.
pub(crate) const MAX_RESULT_BYTES: usize = DEFAULT_MAX_RESULT_BYTES;

const NARROW_HINT: &str = "Narrow the query to see the rest: add repo, path or language filters, or use a more specific pattern.";

/// `result` unchanged when it fits [`MAX_RESULT_BYTES`]; otherwise a
/// successful text result with a head/tail preview of `text` (the report as
/// a direct call renders it) and [`NARROW_HINT`].
pub(crate) async fn bounded_report(result: CallToolResult, text: String) -> CallToolResult {
    bounded_report_within(result, text, MAX_RESULT_BYTES).await
}

async fn bounded_report_within(
    result: CallToolResult,
    text: String,
    budget: usize,
) -> CallToolResult {
    if serialized_len(&result) <= budget {
        return result;
    }
    let notice = format!(
        "{} {NARROW_HINT}",
        result_limit_notice(
            "Search result",
            budget,
            text.len(),
            "application/json",
            None
        )
    );
    let job = FitJob {
        source: text.into(),
        mime: "application/json".to_owned(),
        policy: OutputPolicy {
            shape: ResultShape::Text,
            ..OutputPolicy::default()
        },
        url: None,
        notice: notice.clone(),
        budget,
        wrap: Box::new(|text| {
            serde_json::to_value(CallToolResult::success(vec![ContentBlock::text(text)]))
                .unwrap_or(Value::Null)
        }),
    };
    job.run()
        .await
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_else(|| CallToolResult::success(vec![ContentBlock::text(notice)]))
}

fn serialized_len(result: &CallToolResult) -> usize {
    serde_json::to_vec(result).map_or(usize::MAX, |bytes| bytes.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(lines: usize) -> String {
        (0..lines)
            .map(|n| format!("  \"line {n:05}\": \"{}\",\n", "x".repeat(60)))
            .collect()
    }

    fn text_of(result: &CallToolResult) -> &str {
        &result.content[0].as_text().expect("text block").text
    }

    #[tokio::test]
    async fn small_reports_pass_through_unchanged() {
        let text = report(10);
        let result = CallToolResult::success(vec![ContentBlock::text(text.clone())]);
        let before = serde_json::to_vec(&result).unwrap();
        let after = bounded_report(result, text).await;
        assert_eq!(serde_json::to_vec(&after).unwrap(), before);
    }

    #[tokio::test]
    async fn oversized_reports_keep_both_ends_and_suggest_narrowing() {
        let text = report(3000);
        assert!(text.len() > MAX_RESULT_BYTES);
        for result in [
            CallToolResult::success(vec![ContentBlock::text(text.clone())]),
            CallToolResult::structured(serde_json::json!({ "report": text })),
        ] {
            let bounded = bounded_report(result, text.clone()).await;
            assert!(serde_json::to_vec(&bounded).unwrap().len() <= MAX_RESULT_BYTES);
            assert_ne!(bounded.is_error, Some(true));
            assert!(bounded.structured_content.is_none());
            let preview = text_of(&bounded);
            assert!(preview.starts_with("[Search result exceeded the 131072-byte result limit"));
            assert!(preview.contains(NARROW_HINT));
            assert!(preview.contains("\"line 00000\""));
            assert!(preview.contains("\"line 02999\""));
            assert!(!preview.contains("\"line 01500\""));
            assert!(preview.contains("omitted; original not retained]"));
        }
    }

    #[tokio::test]
    async fn notice_alone_when_the_budget_is_tiny() {
        let text = report(100);
        let result = CallToolResult::success(vec![ContentBlock::text(text.clone())]);
        let bounded = bounded_report_within(result, text, 300).await;
        assert!(text_of(&bounded).contains(NARROW_HINT));
        assert_ne!(bounded.is_error, Some(true));
    }
}
