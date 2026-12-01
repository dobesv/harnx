use super::super::{text_content, CallToolResult, ContentBlock};
use crate::server::overflow::{present, Report};
use harnx_core::safety::TruncateOpts;
use harnx_structure::overflow::OverflowMode;

#[tokio::test]
async fn failed_stdout_outline_keeps_diagnostic_values_visible() {
    let source =
        serde_json::json!({"data":"x".repeat(20_000),"error":"stdout-only failure"}).to_string();
    let opts = TruncateOpts {
        max_output_bytes: 4096,
        ..Default::default()
    };
    let result = present(
        CallToolResult::success(vec![ContentBlock::text("exit_code: 7\nmarker")]),
        Report {
            marker: "marker",
            fallback: "original",
            stdout: &source,
            stderr: "",
            execution_id: "example",
            mode: OverflowMode::Auto,
            opts: &opts,
            complete: true,
            status: "exited",
            exit_code: Some(7),
        },
    )
    .await;
    let text = text_content(&result);
    assert!(text.contains("table of contents"), "{text}");
    assert!(text.contains("stdout-only failure"), "{text}");
    assert!(text.contains("exit_code: 7"));
    assert!(serde_json::to_vec(&result).unwrap().len() <= 4096);
}

#[tokio::test]
async fn unavailable_outline_bounds_large_headers_streams_and_tiny_budgets() {
    let source = "plain output\n".repeat(3000);
    for (header, budget) in [
        ("small".into(), 4096),
        ("metadata".repeat(5000), 4096),
        ("metadata".repeat(5000), 0),
    ] {
        let opts = TruncateOpts {
            max_output_bytes: budget,
            ..Default::default()
        };
        let result = present(
            CallToolResult::success(vec![ContentBlock::text(format!("{header}\nmarker"))]),
            Report {
                marker: "marker",
                fallback: &source,
                stdout: &source,
                stderr: "failure diagnostic",
                execution_id: "example",
                mode: OverflowMode::Outline,
                opts: &opts,
                complete: true,
                status: "exited",
                exit_code: Some(7),
            },
        )
        .await;
        let text = text_content(&result);
        assert!(
            serde_json::to_vec(&result).unwrap().len() <= budget.max(600),
            "{text}"
        );
        if budget > 0 {
            assert!(text.contains("Outline unavailable"));
            assert!(text.contains("failure diagnostic"));
        } else {
            assert!(text.contains("exit_code: 7"));
            assert!(text.contains("read_exec_log"));
        }
    }
}

#[tokio::test]
async fn incomplete_or_lossy_streams_never_become_complete_outlines() {
    let source = serde_json::json!({"data":"x".repeat(20_000)}).to_string();
    let opts = TruncateOpts {
        max_output_bytes: 4096,
        ..Default::default()
    };
    for mode in [OverflowMode::Auto, OverflowMode::Outline] {
        let result = present(
            CallToolResult::success(vec![ContentBlock::text("marker")]),
            Report {
                marker: "marker",
                fallback: "ordinary truncated streams",
                stdout: &source,
                stderr: "error-tail",
                execution_id: "example",
                mode,
                opts: &opts,
                complete: false,
                status: "running",
                exit_code: None,
            },
        )
        .await;
        assert!(!text_content(&result).contains("table of contents"));
        assert_eq!(
            text_content(&result).contains("Outline unavailable"),
            mode == OverflowMode::Outline
        );
    }
}

#[tokio::test]
async fn fitting_diagnostics_are_preserved_and_reduced_ones_have_a_recovery_route() {
    let source = serde_json::json!({"data":"x".repeat(40_000)}).to_string();
    for (budget, stderr) in [
        (8192, "diagnostic\n".repeat(100)),
        (4096, "diagnostic\n".repeat(3000)),
    ] {
        let opts = TruncateOpts {
            max_output_bytes: budget,
            ..Default::default()
        };
        let result = present(
            CallToolResult::success(vec![ContentBlock::text("marker")]),
            Report {
                marker: "marker",
                fallback: "original",
                stdout: &source,
                stderr: &stderr,
                execution_id: "example",
                mode: OverflowMode::Auto,
                opts: &opts,
                complete: true,
                status: "exited",
                exit_code: Some(0),
            },
        )
        .await;
        let text = text_content(&result);
        assert!(text.contains("table of contents"), "{text}");
        assert!(serde_json::to_vec(&result).unwrap().len() <= budget);
        if budget == 8192 {
            assert!(text.contains(&stderr));
        } else {
            assert!(text.contains("diagnostic preview truncated"));
            assert!(text.contains("read_exec_log"));
            assert!(text.contains("offset"));
        }
    }
}

#[tokio::test]
async fn both_structured_streams_get_a_page_before_either_grows() {
    let data: serde_json::Map<String, serde_json::Value> = (0..100)
        .map(|i| {
            (
                format!("item_{i}"),
                serde_json::json!("payload".repeat(200)),
            )
        })
        .collect();
    let source = serde_json::Value::Object(data).to_string();
    let opts = TruncateOpts {
        max_output_bytes: 6000,
        ..Default::default()
    };
    let result = present(
        CallToolResult::success(vec![ContentBlock::text("marker")]),
        Report {
            marker: "marker",
            fallback: "original",
            stdout: &source,
            stderr: &source,
            execution_id: "example",
            mode: OverflowMode::Auto,
            opts: &opts,
            complete: true,
            status: "exited",
            exit_code: Some(0),
        },
    )
    .await;
    assert_eq!(
        text_content(&result).matches("table of contents").count(),
        2
    );
    assert!(serde_json::to_vec(&result).unwrap().len() <= 6000);
}
