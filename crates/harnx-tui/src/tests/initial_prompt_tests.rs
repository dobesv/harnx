use super::*;
use crate::types::{InitialPrompt, ModalState};

fn user_texts(tui: &Tui) -> Vec<&str> {
    tui.app
        .transcript
        .iter()
        .filter_map(|item| match item {
            TranscriptItem::UserText { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

fn composer_text(tui: &Tui) -> String {
    tui.app.input.lines().join("\n")
}

/// Start with `text` as the initial prompt and run its turn to the end.
async fn assert_sent_as_first_message(session: &str, text: &str) {
    let config = test_config_with_mock_client_and_agent("test-agent", Some(session));
    let mock_client = Arc::new(
        MockClient::builder()
            .global_config(config.clone())
            .add_turn(MockTurnBuilder::new().add_text_chunk("done").build())
            .build(),
    );
    let _guard = TestStateGuard::new(Some(mock_client.clone())).await;
    let mut harness = TuiTestHarness::with_config(config).await;

    harness
        .tui()
        .apply_initial_prompt(InitialPrompt::Send(text.into()))
        .await
        .unwrap();

    assert!(!harness.tui().app.should_quit);
    assert!(harness.tui().app.llm_busy);
    assert_eq!(composer_text(harness.tui()), "");
    assert_eq!(user_texts(harness.tui()), [text]);

    harness
        .sync()
        .wait_until_mock_exhausted(&mock_client, Duration::from_secs(5))
        .await
        .unwrap();
    harness.drain_and_settle().await.unwrap();
    assert!(!harness.tui().app.llm_busy);
}

#[tokio::test]
async fn initial_prompt_is_sent_as_the_first_message() {
    assert_sent_as_first_message("initial-prompt-session", "Fix the bug").await;
}

#[tokio::test]
async fn initial_prompt_starting_with_a_dot_is_sent_as_a_message() {
    assert_sent_as_first_message("initial-prompt-dot-session", ".exit is broken").await;
}

#[tokio::test]
async fn initial_prompt_waits_in_the_composer_behind_a_picker() {
    let tmp = tempfile::tempdir().unwrap();
    let _lock = ENV_LOCK.lock().await;
    let _env = TestEnvironment::set(tmp.path());
    let config = test_config_with_mock_client_and_agent("test-agent", None);
    let mut tui = Tui::init(&config).await.unwrap();

    tui.apply_initial_prompt(InitialPrompt::Send("line one\nline two".into()))
        .await
        .unwrap();

    assert!(matches!(
        tui.app.modal,
        Some(ModalState::SessionPicker { .. })
    ));
    assert_eq!(composer_text(&tui), "line one\nline two");
    assert!(!tui.app.llm_busy);
    assert!(user_texts(&tui).is_empty());

    // Row zero is "New session".
    tui.flush_history_work_for_test().await;
    tui.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .await
        .unwrap();
    tui.flush_history_work_for_test().await;

    assert!(tui.app.modal.is_none());
    assert!(config.read().session.is_some());
    assert_eq!(composer_text(&tui), "line one\nline two");
}

#[tokio::test]
async fn initial_draft_waits_in_the_composer() {
    let config =
        test_config_with_mock_client_and_agent("test-agent", Some("initial-draft-session"));
    let mut tui = Tui::init(&config).await.unwrap();

    tui.apply_initial_prompt(InitialPrompt::Draft("line one\nline two".into()))
        .await
        .unwrap();

    assert!(tui.app.modal.is_none());
    assert_eq!(composer_text(&tui), "line one\nline two");
    assert!(!tui.app.llm_busy);
    assert!(user_texts(&tui).is_empty());
}
