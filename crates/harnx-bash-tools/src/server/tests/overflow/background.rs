// qual:allow(srp, max_independent_clusters=3) reason: "Keep these independent background-overflow regressions together: signal exit status, wait/log recovery, and ordinary control-byte reads. They share a feature rather than a test call graph."
use super::{extract_field, fixture, json, read_exec_log_params, text_content};
use crate::server::tests::{spawn_params, wait_params_with};
use crate::server::WaitOptions;

#[cfg(unix)]
#[tokio::test]
async fn compact_background_fallback_preserves_signal_exit_status() {
    let (dir, server) = fixture();
    std::fs::write(dir.path().join("input.txt"), "plain output\n".repeat(3000)).unwrap();
    let spawned = server
        .spawn_impl(spawn_params("cat input.txt; kill -TERM $$", dir.path()))
        .await
        .unwrap();
    let id = extract_field(&text_content(&spawned), "execution_id");
    let result = server
        .wait_impl(wait_params_with(
            id,
            WaitOptions {
                seconds: Some(30),
                max_output_bytes: Some(1024),
                on_overflow: Some(harnx_structure::overflow::OverflowMode::Outline),
                ..Default::default()
            },
        ))
        .await
        .unwrap();
    let text = text_content(&result);
    assert!(text.contains("exit_code: 143"), "{text}");
    assert!(text.contains("Outline unavailable"));
    assert!(text.contains("read_exec_log"));
    assert!(serde_json::to_vec(&result).unwrap().len() <= 1024);
}

#[tokio::test]
async fn background_wait_and_byte_selected_logs_remain_recoverable() {
    let (dir, server) = fixture();
    let source = json!({"payload":"é".repeat(15_000),"target":42}).to_string();
    std::fs::write(dir.path().join("input.json"), &source).unwrap();
    let spawned = server
        .spawn_impl(spawn_params("cat input.json", dir.path()))
        .await
        .unwrap();
    let id = extract_field(&text_content(&spawned), "execution_id");
    let mut wait = wait_params_with(
        id.clone(),
        WaitOptions {
            seconds: Some(30),
            ..Default::default()
        },
    );
    wait.max_output_bytes = Some(4096);
    let result = server.wait_impl(wait).await.unwrap();
    assert!(
        text_content(&result).contains("table of contents"),
        "{}",
        text_content(&result)
    );
    let mut select = read_exec_log_params(&id, "stdout");
    select.select = Some("/payload".into());
    select.byte_offset = Some(10);
    select.max_output_bytes = Some(17);
    select.line_numbers = Some(false);
    let selected = server.structural_log(select, true).await.unwrap();
    let fields = selected.structured_content.unwrap();
    let text = fields["text"].as_str().unwrap();
    assert!(text.len() <= 17);
    assert!(fields["next_byte_offset"].as_u64().unwrap() > 10);
    let options = WaitOptions {
        on_overflow: Some(harnx_structure::overflow::OverflowMode::HeadTail),
        max_output_bytes: Some(4096),
        ..Default::default()
    };
    let result = server
        .wait_impl(wait_params_with(&id, options))
        .await
        .unwrap();
    assert!(!text_content(&result).contains("table of contents"));
    let options = WaitOptions {
        on_overflow: Some(harnx_structure::overflow::OverflowMode::Outline),
        head_lines: Some(1),
        ..Default::default()
    };
    let error = server
        .wait_impl(wait_params_with(&id, options))
        .await
        .unwrap_err();
    assert!(error.message.contains("cannot combine"));
}

#[tokio::test]
async fn non_overflowing_log_control_bytes_keep_ordinary_content() {
    let (dir, server) = fixture();
    std::fs::write(dir.path().join("input.txt"), "visible\0text\n").unwrap();
    let result = server
        .exec_command_impl(super::exec_params("cat input.txt", dir.path()))
        .await
        .unwrap();
    let id = extract_field(&text_content(&result), "execution_id");
    let mut params = read_exec_log_params(&id, "stdout");
    params.on_overflow = Some(harnx_structure::overflow::OverflowMode::Outline);
    let result = server.read_exec_log_impl(params).await.unwrap();
    let text = text_content(&result);
    assert!(text.contains("visibletext"), "{text}");
    assert!(!text.contains("Outline unavailable"));
}

mod strict;

mod strict_paths;
