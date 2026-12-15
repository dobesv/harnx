use super::*;
use harnx_core::pending_interaction::{PendingInteractionRequest, PendingInteractionSummary};
use serde_json::json;

fn completed(response: Option<&str>, error: Option<&str>) -> CompletedSubagentTurn {
    CompletedSubagentTurn {
        session_id: "child".into(),
        result: Some(NatsTurnResult {
            response: response.map(str::to_owned),
            error: error.map(str::to_owned),
            session_id: "child".into(),
            user_msg_seq: 1,
            user_msg_id: "real-prompt".into(),
            was_cancelled: false,
        }),
        progress: SubAgentProgress {
            pending_interaction: None,
            invocation_id: "diagnostic-not-prompt".into(),
            agent: "helper".into(),
            session_id: "child".into(),
            status: SubAgentProgressStatus::Done,
            elapsed_ms: 25,
            usage: Default::default(),
            tool_call_count: 2,
            title: Some("unchanged title".into()),
            tool_call_id: Some("parent-call".into()),
        },
        termination: None,
    }
}

#[tokio::test]
async fn nats_sync_result_preserves_fitting_blocked_and_no_response_contracts() -> Result<()> {
    let (_server, _js, toolset) =
        super::super::super::child_metadata_tests::broker_toolset("helper", "local").await?;
    let normal = completed(Some("small response"), None);
    let mut progress = normal.progress.clone();
    progress.tool_call_id = None;
    let expected = json!({
        "session_id": "child", "response": "small response",
        "sub_agent": child_source(&toolset, "child"), "sub_agent_progress": progress
    });
    assert_eq!(result_value(&toolset, &normal)?, expected);
    for error in [None, Some("ordinary provider error")] {
        let empty = completed(None, error);
        let expected =
            super::super::super::require_response(empty.result.as_ref().unwrap()).unwrap_err();
        assert_eq!(
            result_value(&toolset, &empty).unwrap_err().to_string(),
            expected.to_string()
        );
    }
    let mut blocked = completed(None, None);
    let pending = PendingInteractionSummary {
        agent: "helper".into(),
        cluster: "local".into(),
        session_id: "child".into(),
        request: PendingInteractionRequest::Interaction {
            interaction_id: "input-id".into(),
            request_seq: 7,
            interaction_kind: "confirm".into(),
        },
        tool_name: "fs_write".into(),
        message: "confirm?".into(),
        pending_count: 0,
    };
    blocked.progress.pending_interaction = Some(pending.clone());
    let mut progress = blocked.progress.clone();
    progress.tool_call_id = None;
    assert_eq!(
        result_value(&toolset, &blocked)?,
        json!({
            "session_id": "child", "prompt_id": "real-prompt", "status": "blocked", "terminal": false,
            "pending_interaction": pending, "sub_agent": child_source(&toolset, "child"), "sub_agent_progress": progress
        })
    );
    Ok(())
}

#[tokio::test]
async fn nats_sync_result_reports_metadata_overflow_after_completed_turn_without_mutation(
) -> Result<()> {
    let (_server, _js, toolset) =
        super::super::super::child_metadata_tests::broker_toolset("helper", "local").await?;
    let mut finished = completed(Some("answer"), None);
    finished.progress.title = Some("\"\\😀".repeat(40_000));
    let before = serde_json::to_value(&finished.progress)?;
    let ToolInvokeError::Recoverable(message) = result_value(&toolset, &finished).unwrap_err()
    else {
        anyhow::bail!("recoverable metadata diagnostic");
    };
    assert!(message.contains("Child turn has completed"));
    assert!(message.contains("session_load(session_id=\"child\")"));
    assert!(
        serde_json::to_vec(&json!({"is_error": true, "error": message}))?.len()
            <= super::super::super::response_fit::RESULT_MAX_BYTES
    );
    assert_eq!(serde_json::to_value(&finished.progress)?, before);
    assert_eq!(
        finished.result.as_ref().unwrap().response.as_deref(),
        Some("answer")
    );
    Ok(())
}

#[tokio::test]
async fn nats_sync_synthetic_overflow_preserves_termination_without_false_history_promise(
) -> Result<()> {
    let (_server, _js, toolset) =
        super::super::super::child_metadata_tests::broker_toolset("helper", "local").await?;
    for kind in [
        TerminationKind::Timeout,
        TerminationKind::BudgetExceeded,
        TerminationKind::Repetition,
        TerminationKind::CompactionLimit,
    ] {
        let mut finished = completed(None, None);
        let sink = InvocationBufferingSink::new(Arc::new(NullSink));
        let mut stop = synthesize_termination(
            TerminationSpec {
                timeout: None,
                kind,
                budget: (kind == TerminationKind::BudgetExceeded).then_some(20),
                repetition: (kind == TerminationKind::Repetition)
                    .then(|| harnx_core::loop_guard::RepetitionTerminal::tool_calls("fs_read", 4)),
                compaction_limit: (kind == TerminationKind::CompactionLimit).then_some(
                    crate::CompactionLimitTerminal {
                        limit: 2,
                        compactions: 2,
                    },
                ),
            },
            "child",
            &finished.progress,
            &sink,
            None,
        );
        stop.response = "synthetic generated text 😀\"\\\n".repeat(20_000);
        let details = stop.termination_json();
        finished.termination = Some(stop);
        let result = result_value(&toolset, &finished)?;
        assert!(
            serde_json::to_vec(&result)?.len()
                <= super::super::super::response_fit::RESULT_MAX_BYTES
        );
        assert_eq!(result["termination"], details);
        assert_eq!(result["response_truncated"], true);
        assert!(result["response_truncation_hint"]
            .as_str()
            .context("hint")?
            .contains("exact generated text is not stored in history"));
        assert!(!result["response_truncation_hint"]
            .as_str()
            .unwrap()
            .contains("session_load("));
    }
    Ok(())
}
