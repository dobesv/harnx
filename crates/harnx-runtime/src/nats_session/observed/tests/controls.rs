use super::*;
use crate::{nats_session::observed::approval, surfaces};
use harnx_core::{interaction::InteractionResponse, tool::ToolCall};
use serde_json::json;

fn calls(id: &str) -> SessionLogEntry {
    SessionLogEntry::ToolCalls {
        text: "large ignored text".repeat(4096),
        thought: None,
        calls: vec![ToolCall::new(
            "read".into(),
            json!({"large": "args".repeat(4096)}),
            Some(id.into()),
            None,
        )],
        timestamp: None,
        fence_token: Some(1),
    }
}

fn request(id: &str) -> SessionLogEntry {
    SessionLogEntry::HitlApprovalRequested {
        tool_call_id: id.into(),
        summary: "approval".into(),
        fence_token: 1,
    }
}

async fn check_approvals(session: &NatsSession, log: &NatsSessionLog) {
    let plan = session.observer_plan().await.unwrap();
    let entries = log.load_events_latest_async().await.unwrap();
    let canonical = crate::nats_worker::derive_pending_hitl_approvals(&entries).unwrap();
    let expected: Vec<_> = canonical
        .into_iter()
        .map(|pending| approval::ApprovalIdentity {
            round: pending.tool_round_seq,
            request: pending.request_seq,
            tool: pending.tool_call_id,
            interaction: pending.interaction_id,
        })
        .collect();
    assert_eq!(approval::pending(&plan).await.unwrap(), expected);
    for tool in ["one", "two"] {
        let reference = ApprovalRef {
            invocation_id: "unused".into(),
            tool_round_seq: 2,
            request_seq: 3,
            tool_call_id: tool.into(),
        };
        let exact = crate::nats_session::hitl::ApprovalRequest::from(&reference);
        assert_eq!(
            approval::decision(&plan, &reference).await.unwrap(),
            exact.decision_with_note(&entries).unwrap()
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn approval_identity_queries_match_materialized_reader_across_mutations() {
    let (_server, session, log) = fixture("control-approvals").await;
    for entry in [
        message("root", MessageRole::User, "history"),
        calls("one"),
        request("one"),
    ] {
        log.append_event_async(&entry).await.unwrap();
    }
    check_approvals(&session, &log).await;
    for entry in [
        SessionLogEntry::HitlApprovalDecision {
            tool_call_id: "one".into(),
            approved: true,
            note: Some("original".into()),
            fence_token: 1,
        },
        request("one"),
        calls("two"),
        request("two"),
        SessionLogEntry::Cancel {
            cancellation_id: Some("cancel".into()),
            requested_by: None,
            fence_token: 0,
            timestamp: None,
        },
        SessionLogEntry::Clear,
    ] {
        log.append_event_async(&entry).await.unwrap();
        check_approvals(&session, &log).await;
    }
    log.append_event_async(&SessionLogEntry::EditEntries {
        from: 8,
        to: 9,
        replacements: vec![],
    })
    .await
    .unwrap();
    check_approvals(&session, &log).await;
    log.append_event_async(&SessionLogEntry::Rewind { after_seq: 4 })
        .await
        .unwrap();
    check_approvals(&session, &log).await;
}

fn interaction() -> SessionLogEntry {
    SessionLogEntry::InteractionRequested {
        tool_round_seq: 2,
        tool_call_id: "one".into(),
        interaction_id: "interaction".into(),
        producer: "test".into(),
        step_path: vec![],
        key: "key".into(),
        kind: "confirm".into(),
        payload: json!({}),
        summary: "confirm".into(),
        chain_version: "v1".into(),
        checkpoint: "checkpoint".into(),
        fence_token: 1,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interaction_recovery_reads_only_matching_generation_and_keeps_double_pass() {
    let (_server, session, log) = fixture("control-interaction").await;
    let response = InteractionResponse {
        action: "approve".into(),
        data: Default::default(),
        note: None,
    };
    let rows = [
        message("root", MessageRole::User, &"large".repeat(32768)),
        calls("one"),
        interaction(),
        SessionLogEntry::InteractionResponse {
            request_seq: 3,
            interaction_id: "interaction".into(),
            tool_call_id: "one".into(),
            response: response.clone(),
            fence_token: 1,
        },
        terminal(1),
        SessionLogEntry::Rewind { after_seq: 3 },
    ];
    for entry in rows {
        log.append_event_async(&entry).await.unwrap();
        let plan = session.observer_plan().await.unwrap();
        let entries = log.load_events_latest_async().await.unwrap();
        let effective =
            harnx_core::session_reconstruct::apply_log_mutations_nats(&entries).unwrap();
        for seq in [3, 99] {
            let expected = crate::nats_session::interaction_decision::evaluate_interaction_outcome(
                &effective,
                "interaction",
                seq,
                &response,
                0,
            );
            assert_eq!(
                NatsSession::observed_interaction_outcome(&plan, "interaction", seq, &response, 0)
                    .await
                    .unwrap()
                    .1,
                expected
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn watched_error_is_scoped_to_first_covering_terminal_not_latest_turn() {
    let (_server, session, log) = fixture("control-error").await;
    let first = log
        .append_event_async(&message("first", MessageRole::User, "first"))
        .await
        .unwrap();
    log.append_event_async(&terminal(first)).await.unwrap();
    let second = log
        .append_event_async(&message("second", MessageRole::User, "second"))
        .await
        .unwrap();
    log.append_event_async(&SessionLogEntry::Error {
        message: "second failed".into(),
        timestamp: None,
        fence_token: 1,
    })
    .await
    .unwrap();
    let third = log
        .append_event_async(&message("third", MessageRole::User, "third"))
        .await
        .unwrap();
    let plan = session.observer_plan().await.unwrap();
    assert_eq!(plan.terminal_error_for_prompt(first).await.unwrap(), None);
    assert_eq!(
        plan.terminal_error_for_prompt(second)
            .await
            .unwrap()
            .as_deref(),
        Some("second failed")
    );
    assert_eq!(plan.terminal_error_for_prompt(third).await.unwrap(), None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn surface_recovery_keeps_raw_first_wins_after_action_is_edited_out() {
    let (_server, session, log) = fixture("control-surface").await;
    log.append_event_async(&message("large", MessageRole::User, &"large".repeat(32768)))
        .await
        .unwrap();
    let entry = SessionLogEntry::SurfaceAction {
        surface_id: "surface".into(),
        publish_seq: 1,
        action: "submit".into(),
        data: json!({}),
        note: None,
        user_message: None,
        visibility: "note".into(),
        note_text: Some("done".into()),
        fence_token: 1,
    };
    log.append_event_async(&entry).await.unwrap();
    log.append_event_async(&SessionLogEntry::EditEntries {
        from: 2,
        to: 2,
        replacements: vec![],
    })
    .await
    .unwrap();
    let submission = surfaces::SurfaceActionSubmission {
        surface_id: "surface".into(),
        publish_seq: 1,
        response: InteractionResponse {
            action: "submit".into(),
            data: Default::default(),
            note: None,
        },
        user_message: None,
    };
    let session = session.with_observer_reads_pinned(None).await.unwrap();
    let read = session.read_surface_action(&submission).await.unwrap();
    assert_eq!(read.entries.len(), 1);
    assert_eq!(read.tail, 3);
    assert_eq!(
        surfaces::validate_surface_submission(&read.entries, &submission).unwrap_err(),
        surfaces::SurfaceActionOutcome::AlreadyApplied
    );
    assert!(session
        .observed_turn_text_delivered(&"large".repeat(32768))
        .await
        .unwrap());
}

mod parity;
