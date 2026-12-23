use super::*;
use harnx_core::hooks::{HookEventKind, HooksConfig};
use harnx_runtime::event_hooks::{run_event_hooks, EventHookInput};

#[tokio::test]
async fn failed_event_hook_reaches_the_client_without_failing_the_run() {
    let hooks: HooksConfig = serde_json::from_value(json!({
        "Stop": [{ "name": "notify", "bash": "harnx-missing-hook-command --now" }],
    }))
    .unwrap();
    let mut config = Config::default();
    config.data.hooks = Some(Box::new(hooks));
    let config = Arc::new(harnx_runtime::config::ConfigLock::new(config));
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Event>();
    let sink = Arc::new(AgUiSink::new(tx, MessageId::from(uuid::Uuid::new_v4())));

    let input = EventHookInput {
        event: HookEventKind::Stop,
        ..Default::default()
    };
    harnx_core::sink::with_agent_event_sink(
        sink.clone(),
        run_event_hooks(
            &config,
            &input,
            &harnx_runtime::utils::create_abort_signal(),
            || async { panic!("hooks without tools must not build a tool context") },
        ),
    )
    .await
    .unwrap();

    let events = collect_events(&mut rx);
    let [Event::Custom(CustomEvent { name, value, .. })] = events.as_slice() else {
        panic!("expected one notice, got {events:?}");
    };
    assert_eq!(name, "notice");
    assert_eq!(value["level"], json!("warning"));
    let message = value["message"].as_str().unwrap();
    for token in ["Stop", "notify", "harnx-missing-hook-command"] {
        assert!(message.contains(token), "{token}: {message}");
    }
    assert!(sink.take_run_error().is_none());
}
