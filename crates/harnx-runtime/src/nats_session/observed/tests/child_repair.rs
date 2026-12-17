use super::*;
use harnx_core::{
    api_types::CompletionTokenUsage,
    event::{SubAgentProgress, SubAgentProgressStatus, TurnEvent},
    session::ToolOutput,
};
use serde_json::json;

#[derive(Default)]
struct RepairSink(std::sync::Mutex<Vec<AgentEvent>>);
impl AgentEventSink for RepairSink {
    fn emit(&self, event: AgentEvent) {
        self.0.lock().unwrap().push(event);
    }
}

fn completed_child(invocation: &str) -> SessionLogEntry {
    SessionLogEntry::ToolResults {
        handoff_selection: None,
        timestamp: None,
        results: vec![ToolOutput {
            user_surfaces: Vec::new(),
            id: Some("child-call".into()),
            name: "session_prompt".into(),
            output: json!({"response": "large child response".repeat(8192), "sub_agent_progress": SubAgentProgress {
                pending_interaction: None,
                invocation_id: invocation.into(),
                agent: "child-agent".into(),
                session_id: "child-session".into(),
                status: SubAgentProgressStatus::Done,
                elapsed_ms: 123,
                usage: CompletionTokenUsage::default(),
                tool_call_count: 3,
                title: Some("Child title".into()),
                tool_call_id: None,
            }}),
            markdown: None,
            content: Vec::new(),
            switch_agent: None,
            coalesce_key: None,
        }],
    }
}

/// A watched prompt whose child finished, between an earlier and a later
/// prompt's children; the watched prompt is entry 2.
fn watched_prompt_entries() -> [SessionLogEntry; 6] {
    [
        completed_child("before-prompt"),
        message("watched", MessageRole::User, "run child"),
        completed_child("watched-child"),
        terminal(2),
        message("later", MessageRole::User, "later prompt"),
        completed_child("later-child"),
    ]
}

/// What two follow passes over the watched prompt emit.
async fn follow_twice(plan: &crate::observer_replay::ReplayPlan) -> Vec<AgentEvent> {
    let sink = Arc::new(RepairSink::default());
    let events: Arc<dyn AgentEventSink> = sink.clone();
    let mut output = super::super::output::FollowOutput::default();
    for _ in 0..2 {
        output.sync(plan, 2, &events).await.unwrap();
    }
    let emitted = std::mem::take(&mut *sink.0.lock().unwrap());
    emitted
}

/// The watched prompt's child, and no other, was reported once as done, and
/// nothing ended the turn.
fn assert_watched_child_repaired_once(emitted: &[AgentEvent]) {
    let children: Vec<_> = emitted
        .iter()
        .filter_map(|event| match event {
            AgentEvent::Turn(TurnEvent::SubAgentProgress(progress)) => Some(progress),
            _ => None,
        })
        .collect();
    assert_eq!(children.len(), 1, "one repair, of the watched child only");
    assert_eq!(children[0].invocation_id, "watched-child");
    assert_eq!(children[0].title.as_deref(), Some("Child title"));
    assert_eq!(children[0].tool_call_id.as_deref(), Some("child-call"));
    assert_eq!(children[0].status, SubAgentProgressStatus::Done);
    assert!(!emitted
        .iter()
        .any(|event| matches!(event, AgentEvent::Turn(TurnEvent::Ended { .. }))));
}

/// The same repair for a session in a shared cohort stream, whose neighbor
/// writes child results of its own between the session's entries.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cohort_follow_repairs_lost_child_progress_once_within_watched_prompt_terminal() {
    let (_server, session, log, neighbor) =
        crate::nats_session::cohort_layout_support::cohort_fixture("cohort-child-repair").await;
    for entry in watched_prompt_entries() {
        log.append_event_async(&entry).await.unwrap();
        neighbor
            .append_event_async(&completed_child("neighbor-child"))
            .await
            .unwrap();
    }
    let plan = session.observer_plan().await.unwrap();
    let metadata_before = serde_json::to_string(plan.metadata()).unwrap();
    assert!(!metadata_before.contains("large child response"));
    assert!(!metadata_before.contains("Child title"));
    assert_watched_child_repaired_once(&follow_twice(&plan).await);
    assert_eq!(
        serde_json::to_string(plan.metadata()).unwrap(),
        metadata_before
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bounded_follow_repairs_lost_child_progress_once_within_watched_prompt_terminal() {
    let (_server, session, log) = legacy_fixture("bounded-child-repair").await;
    for entry in watched_prompt_entries() {
        log.append_event_async(&entry).await.unwrap();
    }
    let plan = session.observer_plan().await.unwrap();
    let metadata_before = serde_json::to_string(plan.metadata()).unwrap();
    assert!(!metadata_before.contains("large child response"));
    assert!(!metadata_before.contains("Child title"));
    // Missing unrelated sources cannot break repair for this prompt. Discovery
    // knows their descriptors; only the watched terminal's prefix may be read.
    let stream = session
        .jetstream
        .get_stream(crate::nats_session_log::stream_name_for_session(
            &session.storage_key,
        ))
        .await
        .unwrap();
    stream.delete_message(1).await.unwrap();
    stream.delete_message(6).await.unwrap();
    assert_watched_child_repaired_once(&follow_twice(&plan).await);
    assert_eq!(
        serde_json::to_string(plan.metadata()).unwrap(),
        metadata_before
    );
}
