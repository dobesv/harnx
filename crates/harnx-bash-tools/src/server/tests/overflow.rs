use super::{
    exec_params, extract_field, json, read_exec_log_params, server_with_paths, text_content,
    BashServer, TestDir,
};
use harnx_structure::overflow::OverflowMode;

#[tokio::test]
async fn automatic_outline_retains_exit_status_stderr_and_selectable_log() {
    let (dir, server) = fixture();
    let source =
        json!({"first":"x".repeat(20_000),"target":{"original":7},"last":"y".repeat(20_000)})
            .to_string();
    std::fs::write(dir.path().join("input.json"), &source).unwrap();
    let mut params = exec_params(
        "echo once >> runs; cat input.json; echo diagnostic-tail >&2; exit 7",
        dir.path(),
    );
    params.max_output_bytes = Some(4096);
    let result = server.exec_command_impl(params).await.unwrap();
    let text = text_content(&result);
    assert!(text.contains("table of contents"), "{text}");
    assert!(text.contains("exit_code: 7"), "{text}");
    assert!(text.contains("diagnostic-tail"), "{text}");
    assert!(serde_json::to_vec(&result).unwrap().len() <= 4096);
    let execution_id = extract_field(&text, "execution_id");
    let mut select = read_exec_log_params(&execution_id, "stdout");
    select.select = Some("/target".into());
    select.line_numbers = Some(false);
    let selected = server.read_exec_log_impl(select).await.unwrap();
    assert!(text_content(&selected).contains("\"target\":{\"original\":7}"));
    assert_eq!(
        std::fs::read_to_string(dir.path().join("runs")).unwrap(),
        "once\n"
    );
    let mut log = read_exec_log_params(&execution_id, "stdout");
    log.max_output_bytes = Some(4096);
    let outlined = server.read_exec_log_impl(log).await.unwrap();
    assert!(text_content(&outlined).contains("table of contents"));
    assert!(serde_json::to_vec(&outlined).unwrap().len() <= 4096);
}

#[tokio::test]
async fn explicit_head_tail_and_conflicts_are_honored_before_execution() {
    let (dir, server) = fixture();
    let source = json!({"data":"x".repeat(15_000)}).to_string();
    std::fs::write(dir.path().join("input.json"), &source).unwrap();
    for mode in [None, Some(OverflowMode::Auto), Some(OverflowMode::HeadTail)] {
        let mut params = exec_params("cat input.json", dir.path());
        params.head_lines = Some(1);
        params.max_output_bytes = Some(4096);
        params.on_overflow = mode;
        let result = server.exec_command_impl(params).await.unwrap();
        assert!(!text_content(&result).contains("table of contents"));
    }
    let mut params = exec_params("echo unsafe > marker", dir.path());
    params.on_overflow = Some(OverflowMode::Outline);
    params.tail_lines = Some(0);
    let error = server.exec_command_impl(params).await.unwrap_err();
    assert!(error.message.contains("cannot combine"));
    assert!(!dir.path().join("marker").exists());
}

// qual:test_helper
fn fixture() -> (TestDir, BashServer) {
    let dir = TestDir::new();
    let server = server_with_paths(vec![dir.path().to_path_buf()]);
    (dir, server)
}

mod background;

mod presentation;

mod strict;

mod strict_paths;
