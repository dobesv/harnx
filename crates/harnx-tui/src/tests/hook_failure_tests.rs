use super::*;
use harnx_core::hooks::{HookEventKind, HooksConfig};
use harnx_runtime::event_hooks::{run_event_hooks, EventHookInput};

#[tokio::test]
async fn failed_event_hook_adds_a_warning_row_to_the_transcript() {
    let config = test_config();
    let hooks: HooksConfig = serde_yaml::from_str(
        "Stop:\n  - name: notify\n    bash: harnx-missing-hook-command --now\n",
    )
    .unwrap();
    config.write().data.hooks = Some(Box::new(hooks));
    let mut tui = Tui::init(&config).await.unwrap();
    tui.clear_transcript();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();

    let input = EventHookInput {
        event: HookEventKind::Stop,
        ..Default::default()
    };
    harnx_core::sink::with_agent_event_sink(
        Arc::new(crate::agent_event_sink::TuiAgentEventSink::new(tx)),
        run_event_hooks(
            &config,
            &input,
            &harnx_runtime::utils::create_abort_signal(),
            || async { panic!("hooks without tools must not build a tool context") },
        ),
    )
    .await
    .unwrap();
    while let Ok(event) = rx.try_recv() {
        tui.handle_tui_event(event).await.unwrap();
    }

    let warnings = tui
        .app
        .transcript
        .iter()
        .filter_map(|item| match item {
            TranscriptItem::SystemText(text) if text.starts_with('⚠') => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    for token in ["Stop", "notify", "harnx-missing-hook-command"] {
        assert!(warnings[0].contains(token), "{token}: {warnings:?}");
    }
}
