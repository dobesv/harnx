use super::*;

fn open_session(path: &std::path::Path) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

#[tokio::test]
async fn session_file_names_the_open_session() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("open.json");
    let config = test_config_with_mock_client_and_agent("test-agent", Some("first"));
    let mut tui = Tui::init(&config).await.unwrap();
    tui.refresh_on_tick();
    assert!(!path.exists());

    tui.keep_session_file(&path);
    tui.refresh_on_tick();
    assert_eq!(
        open_session(&path),
        serde_json::json!({"agent": "test-agent", "session_id": "first"})
    );

    config.write().use_session(Some("second")).unwrap();
    tui.refresh_on_tick();
    assert_eq!(open_session(&path)["session_id"], "second");

    // The session picker closes the session while it is open.
    config.write().exit_session().unwrap();
    tui.refresh_on_tick();
    assert_eq!(open_session(&path)["session_id"], "second");
}
