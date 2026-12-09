use super::super::fixture::*;
use anyhow::Result;
use harnx_core::{session::SessionLogEntry, tool::ToolCall};
use harnx_runtime::observer_replay::{resources::descriptor_bytes, ProjectionPlan};
use std::sync::{Arc, Mutex};

#[tokio::test]
async fn nats_observer_resource_control_identity_bytes_exclude_message_and_tool_slots() -> Result<()>
{
    let fixture = Fixture::new().await?;
    fixture
        .append(&[
            user("body"),
            SessionLogEntry::ToolCalls {
                text: "tool prose".into(),
                thought: None,
                calls: vec![ToolCall {
                    id: Some("call-identity".into()),
                    name: "tool".into(),
                    arguments: serde_json::json!({"payload": "arguments"}),
                    thought_signature: None,
                    reasoning_provenance: None,
                }],
                timestamp: None,
                fence_token: None,
            },
            SessionLogEntry::ToolResults {
                results: vec![],
                handoff_selection: None,
                timestamp: None,
            },
        ])
        .await?;
    let messages = fixture.plan().await?;
    assert_eq!(messages.raw().len(), 3);
    assert_eq!(messages.effective().len(), 3);
    assert!(messages.metadata_bytes() > 0);
    assert_eq!(messages.control_identity_bytes(), 0);

    fixture
        .append(&[approval("call-identity", "summary")])
        .await?;
    let mixed = fixture.plan().await?;
    let raw_control = &mixed.raw()[3..];
    let effective_control = &mixed.effective()[3..];
    assert_eq!(raw_control.len(), 1);
    assert_eq!(effective_control.len(), 1);
    let expected = descriptor_bytes(raw_control, 1) + descriptor_bytes(effective_control, 1);
    assert_eq!(mixed.control_identity_bytes(), expected);
    assert!(expected > 0);
    assert!(mixed.metadata_bytes() > expected);
    Ok(())
}

#[derive(Default)]
struct ResourceLogs(Mutex<Vec<(log::Level, String)>>);

impl log::Log for ResourceLogs {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.target() == "harnx_observer_resources" && metadata.level() <= log::Level::Debug
    }

    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            self.0
                .lock()
                .unwrap()
                .push((record.level(), record.args().to_string()));
        }
    }

    fn flush(&self) {}
}

static RESOURCE_LOGS: ResourceLogs = ResourceLogs(Mutex::new(Vec::new()));

#[tokio::test]
async fn nats_observer_resource_read_group_reports_counting_serialization_at_debug() -> Result<()> {
    harnx_core::require_nextest();
    log::set_logger(&RESOURCE_LOGS).expect("nextest isolates logger per test");
    log::set_max_level(log::LevelFilter::Debug);
    let fixture = Fixture::new().await?;
    let payload = "payload-must-not-appear-in-diagnostic: \"\\\n雪🕸".repeat(256);
    fixture.append(&[user(&payload)]).await?;
    let projection = ProjectionPlan::prepare(Arc::new(fixture.plan().await?), false, false).await?;
    assert_eq!(projection.groups().len(), 1);
    let mut reader = projection.reader();
    RESOURCE_LOGS.0.lock().unwrap().clear();
    let group = projection
        .read_group(projection.groups()[0], &mut reader)
        .await?;
    let bytes = serde_json::to_vec(&group.message)?.len();
    assert!(bytes > payload.len());
    let expected = format!("observer_resource decoded_groups=1 decoded_group_bytes={bytes}");
    let logs = RESOURCE_LOGS.0.lock().unwrap().clone();
    assert_eq!(
        logs.iter().filter(|(_, text)| text == &expected).count(),
        1,
        "{logs:?}"
    );
    assert!(logs.contains(&(log::Level::Debug, expected)));
    assert!(logs
        .iter()
        .all(|(_, text)| !text.contains("payload-must-not-appear")));

    log::set_max_level(log::LevelFilter::Info);
    RESOURCE_LOGS.0.lock().unwrap().clear();
    let quiet = projection
        .read_group(projection.groups()[0], &mut reader)
        .await?;
    assert_eq!(
        serde_json::to_vec(&quiet.message)?,
        serde_json::to_vec(&group.message)?
    );
    assert!(RESOURCE_LOGS.0.lock().unwrap().is_empty());
    Ok(())
}
