// qual:allow(srp, max_independent_clusters=3) reason: "Keep strict command delivery regressions together: executed side effects and log recovery, capture integrity, and exact serialized report budgets."
use super::{
    exec_params, extract_field, fixture, read_exec_log_params, text_content, OverflowMode,
};

#[tokio::test]
async fn error_output_failure_keeps_executed_status_and_recoverable_logs() {
    let (dir, server) = fixture();
    let mut params = exec_params("echo once >> runs; printf abc; exit 7", dir.path());
    params.on_overflow = Some(OverflowMode::Error);
    params.max_output_bytes = Some(1);
    let result = server.exec_command_impl(params).await.unwrap();
    assert_eq!(result.is_error, Some(true));
    let text = text_content(&result);
    assert!(text.contains("exit_code: 7"), "{text}");
    assert!(text.contains("read_exec_log"), "{text}");
    assert!(text.contains("side effects"), "{text}");
    let id = extract_field(&text, "execution_id");
    for (cap, failed) in [(3, false), (2, true)] {
        let mut params = read_exec_log_params(&id, "stdout");
        params.on_overflow = Some(OverflowMode::Error);
        params.max_output_bytes = Some(cap);
        params.line_numbers = Some(false);
        let result = server.read_exec_log_impl(params).await.unwrap();
        assert_eq!(result.is_error == Some(true), failed, "{result:?}");
    }
    assert_eq!(
        std::fs::read_to_string(dir.path().join("runs")).unwrap(),
        "once\n"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn error_output_rejects_known_lossy_utf8_capture() {
    let (dir, server) = fixture();
    let mut params = exec_params("printf '\\377'", dir.path());
    params.on_overflow = Some(OverflowMode::Error);
    let result = server.exec_command_impl(params).await.unwrap();
    assert_eq!(result.is_error, Some(true));
    assert!(text_content(&result).contains("UTF-8"));
}

#[tokio::test]
async fn error_command_report_exact_serialized_fit_and_one_byte_overflow() {
    use crate::server::overflow::{present, Report};
    use harnx_core::safety::TruncateOpts;
    use rmcp::model::{CallToolResult, ContentBlock};
    let mut cap = 8192;
    for iteration in 0..3 {
        let opts = TruncateOpts {
            head_lines: usize::MAX,
            tail_lines: 0,
            max_output_bytes: cap,
            ..Default::default()
        };
        let result = present(
            CallToolResult::success(vec![ContentBlock::text("status: running\nmarker")]),
            Report {
                marker: "marker",
                fallback: "unused",
                stdout: "abc\n",
                stderr: "def\n",
                execution_id: "exec-report",
                mode: OverflowMode::Error,
                complete: false,
                status: "running",
                exit_code: None,
                opts: &opts,
            },
        )
        .await;
        assert_eq!(result.is_error == Some(true), iteration == 2, "{result:?}");
        if iteration == 0 {
            cap = serde_json::to_vec(&result).unwrap().len();
        } else if iteration == 1 {
            cap -= 1;
        }
    }
}
