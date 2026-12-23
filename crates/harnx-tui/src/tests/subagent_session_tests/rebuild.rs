//! A transcript rebuilt from the session log links tool calls to their child
//! sessions the way the live events did.

use super::*;
use harnx_core::message::{Message, MessageContent, MessageContentToolCalls, MessageRole};
use harnx_core::tool::{ToolCall, ToolResult};
use std::collections::HashMap;

const CALL: &str = "delegate-call";

fn call_progress(
    key: &MonitoredSessionKey,
    invocation_id: &str,
    status: SubAgentProgressStatus,
    elapsed_ms: u64,
) -> SubAgentProgress {
    SubAgentProgress {
        tool_call_id: Some(CALL.into()),
        ..subagent_progress(key, invocation_id, status, elapsed_ms)
    }
}

/// What a call that ended without a success records: the error, and the child
/// it had bound under `partial_result`.
fn unsuccessful_output(key: &MonitoredSessionKey, cancelled: bool) -> serde_json::Value {
    let mut output = serde_json::json!({
        "is_error": true,
        "error": "child turn failed",
        "partial_result": {
            "session_id": key.session_id,
            "sub_agent": {"agent": key.agent, "session_id": key.session_id},
        },
    });
    if cancelled {
        output["cancellation_id"] = "cancel-1".into();
    }
    output
}

fn rebuild(tui: &mut crate::types::Tui, output: &serde_json::Value) {
    let call = ToolCall::new(
        "researcher_session_prompt".into(),
        serde_json::json!({}),
        Some(CALL.into()),
        None,
    );
    let message = Message::new(
        MessageRole::Tool,
        MessageContent::ToolCalls(MessageContentToolCalls::new(
            vec![ToolResult::new(call, output.clone())],
            String::new(),
            None,
        )),
    );
    let cluster = tui.current_session_cluster();
    tui.app.transcript = crate::lifecycle::messages_to_transcript_items_for_cluster(
        &[message],
        &HashMap::new(),
        Some(&cluster),
    );
}

/// Every child row as (child, status, owning call).
fn child_rows(
    tui: &crate::types::Tui,
) -> Vec<(MonitoredSessionKey, SubAgentStatus, Option<String>)> {
    tui.app
        .transcript
        .iter()
        .filter_map(|item| match item {
            TranscriptItem::SubAgentSession {
                key,
                status,
                tool_call_id,
                ..
            } => Some((key.clone(), status.clone(), tool_call_id.clone())),
            _ => None,
        })
        .collect()
}

fn shows_error(tui: &crate::types::Tui) -> bool {
    tui.app.transcript.iter().any(|item| {
        matches!(item, TranscriptItem::ToolResultMarkdown { text, tool_call_id: Some(id), .. }
            if id == CALL && text.contains("child turn failed"))
    })
}

#[tokio::test]
async fn unsuccessful_call_keeps_its_child_row_after_a_rebuild() {
    for (cancelled, progress_status, row_status) in [
        (
            false,
            SubAgentProgressStatus::Failed,
            SubAgentStatus::Failed,
        ),
        (
            true,
            SubAgentProgressStatus::Cancelled,
            SubAgentStatus::Cancelled,
        ),
    ] {
        let mut harness = TuiTestHarness::new().await;
        let tui = harness.tui();
        tui.clear_transcript();
        let key = monitored_key("researcher", "unsuccessful-child");
        let output = unsuccessful_output(&key, cancelled);
        let running = call_progress(&key, "inv-1", SubAgentProgressStatus::Running, 0);
        let ended = call_progress(&key, "inv-1", progress_status, 5_000);
        for event in [
            AgentEvent::Tool(ToolEvent::Started {
                id: CALL.into(),
                name: "researcher_session_prompt".into(),
                kind: harnx_core::event::ToolKind::Other,
                markdown: None,
                input: serde_json::json!({}),
                locations: vec![],
                coalesce_key: None,
            }),
            AgentEvent::Turn(TurnEvent::SubAgentProgress(running)),
            AgentEvent::Turn(TurnEvent::SubAgentProgress(ended.clone())),
            AgentEvent::Tool(ToolEvent::Completed {
                id: CALL.into(),
                output: output.clone(),
                markdown: None,
            }),
        ] {
            tui.handle_tui_event(TuiEvent::LocalAgent(event))
                .await
                .unwrap();
        }
        let live = child_rows(tui);
        assert_eq!(live, [(key.clone(), row_status, Some(CALL.to_string()))]);
        assert!(shows_error(tui));

        rebuild(tui, &output);
        assert_eq!(child_rows(tui), live);
        assert!(shows_error(tui), "the call's error must stay visible");

        // The child's own monitor reports on the child session, not on this
        // call: its log can be empty, or hold a later prompt that succeeded.
        for status in [SubAgentStatus::Running, SubAgentStatus::Completed] {
            tui.update_subagent_row_status(&key, status);
            assert_eq!(child_rows(tui), live);
        }

        // A snapshot delivered late describes the row the rebuild restored.
        tui.record_subagent_progress(None, ended);
        assert_eq!(child_rows(tui), live);

        tui.app.transcript_focus = tui
            .app
            .transcript
            .iter()
            .position(|item| matches!(item, TranscriptItem::SubAgentSession { .. }));
        assert!(tui.open_focused_root_subagent());
        assert_eq!(open_subagent_keys(tui), [key]);
    }
}

/// A call can fail while the child it dispatched keeps working. The child's
/// next heartbeat takes over the restored row rather than adding a second one.
#[tokio::test]
async fn running_child_of_a_failed_call_updates_the_restored_row() {
    let mut harness = TuiTestHarness::new().await;
    let tui = harness.tui();
    let key = monitored_key("researcher", "detached-child");
    rebuild(tui, &unsuccessful_output(&key, false));

    tui.record_subagent_progress(
        None,
        call_progress(&key, "inv-1", SubAgentProgressStatus::Running, 60_000),
    );

    assert_eq!(
        child_rows(tui),
        [(key.clone(), SubAgentStatus::Running, Some(CALL.to_string()))]
    );
    assert_eq!(
        tui.app.monitored_sessions[&key].invocation_id.as_deref(),
        Some("inv-1")
    );
}

/// Drop every row of a call still running, as a rebuild does because the log
/// has no result for it yet.
async fn drop_running_rows(tui: &mut crate::types::Tui, parent: Option<&MonitoredSessionKey>) {
    let Some(parent) = parent else {
        tui.clear_transcript();
        return;
    };
    tui.handle_tui_event(TuiEvent::SubAgentSessionSnapshot {
        key: parent.clone(),
        snapshot: crate::types::SubAgentSnapshot {
            invocation_id: Some("parent-inv".into()),
            transcript: vec![],
            status: SubAgentStatus::Running,
        },
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn rebuild_leaves_the_monitor_on_the_newer_running_prompt() {
    for nested in [false, true] {
        let mut harness = TuiTestHarness::new().await;
        let tui = harness.tui();
        tui.clear_transcript();
        let parent = nested.then(|| monitored_key("parent", "parent-session"));
        if let Some(parent) = &parent {
            emit_subagent_invocation_started(tui, parent, "parent-inv").await;
        }
        let key = monitored_key("researcher", "shared-child");
        let heartbeat = |invocation_id, elapsed_ms| {
            subagent_progress(
                &key,
                invocation_id,
                SubAgentProgressStatus::Running,
                elapsed_ms,
            )
        };
        tui.record_subagent_progress(parent.as_ref(), heartbeat("older", 0));
        tui.record_subagent_progress(parent.as_ref(), heartbeat("newer", 0));
        let monitor = tui.subagent_monitor_handles[&key].id();

        for order in [["newer", "older"], ["older", "newer"]] {
            drop_running_rows(tui, parent.as_ref()).await;
            for invocation_id in order {
                tui.record_subagent_progress(parent.as_ref(), heartbeat(invocation_id, 0));
                assert_eq!(
                    tui.app.monitored_sessions[&key].invocation_id.as_deref(),
                    Some("newer"),
                    "nested={nested}: a heartbeat from {invocation_id} moved the monitor"
                );
                assert_eq!(tui.subagent_monitor_handles[&key].id(), monitor);
            }
        }
    }
}

/// Opening a session mid-call shows both prompts first through heartbeats,
/// in either order. Their elapsed times say which one started last.
#[tokio::test]
async fn first_heartbeats_after_opening_a_session_pick_the_newer_prompt() {
    for order in [
        [("older", 60_000), ("newer", 20_000)],
        [("newer", 20_000), ("older", 60_000)],
    ] {
        let mut harness = TuiTestHarness::new().await;
        let tui = harness.tui();
        tui.clear_transcript();
        let key = monitored_key("researcher", "shared-child");
        for (invocation_id, elapsed_ms) in order {
            tui.record_subagent_progress(
                None,
                subagent_progress(
                    &key,
                    invocation_id,
                    SubAgentProgressStatus::Running,
                    elapsed_ms,
                ),
            );
        }
        assert_eq!(
            tui.app.monitored_sessions[&key].invocation_id.as_deref(),
            Some("newer")
        );
    }
}
