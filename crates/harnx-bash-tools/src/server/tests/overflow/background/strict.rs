use super::{extract_field, fixture, spawn_params, text_content, wait_params_with, WaitOptions};

#[tokio::test]
async fn explicit_error_background_wait_status_and_capture_loss() {
    use harnx_structure::overflow::OverflowMode;
    let (dir, server) = fixture();
    let mut params = spawn_params("printf abc; exit 7", dir.path());
    params.wait = Some(WaitOptions {
        seconds: Some(30),
        on_overflow: Some(OverflowMode::Error),
        max_output_bytes: Some(1),
        ..Default::default()
    });
    let result = server.spawn_impl(params).await.unwrap();
    assert_eq!(result.is_error, Some(true), "{result:?}");
    let text = text_content(&result);
    assert!(text.contains("exit_code: 7"), "{text}");
    let id = extract_field(&text, "execution_id");
    let wait = server
        .wait_impl(wait_params_with(
            &id,
            WaitOptions {
                seconds: Some(30),
                on_overflow: Some(OverflowMode::Error),
                max_output_bytes: Some(8192),
                ..Default::default()
            },
        ))
        .await
        .unwrap();
    assert_ne!(wait.is_error, Some(true), "{wait:?}");
    let state = server.inner.spawned.lock().await;
    let process = state.entries.get(&id).unwrap();
    std::fs::write(&process.stdout_log_path, [0xff]).unwrap();
    drop(state);
    let wait = server
        .wait_impl(wait_params_with(
            &id,
            WaitOptions {
                seconds: Some(30),
                on_overflow: Some(OverflowMode::Error),
                max_output_bytes: Some(8192),
                ..Default::default()
            },
        ))
        .await
        .unwrap();
    assert_eq!(wait.is_error, Some(true), "{wait:?}");
}
