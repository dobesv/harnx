use super::*;

fn decision(approved: bool) -> SessionLogEntry {
    SessionLogEntry::HitlApprovalDecision {
        tool_call_id: "one".into(),
        approved,
        note: Some("original".into()),
        fence_token: 1,
    }
}

fn edit(from: usize, to: usize, rows: &[SessionLogEntry]) -> SessionLogEntry {
    SessionLogEntry::EditEntries {
        from,
        to,
        replacements: rows
            .iter()
            .map(|row| serde_yaml::to_string(row).unwrap())
            .collect(),
    }
}

async fn check_edited_controls(session: &NatsSession, log: &NatsSessionLog) {
    check_approvals(session, log).await;
    let plan = session.observer_plan().await.unwrap();
    let raw = log.load_events_latest_async().await.unwrap();
    let effective = harnx_core::session_reconstruct::apply_log_mutations_nats(&raw).unwrap();
    for approved in [false, true] {
        assert_eq!(
            approval::already_decided(&plan, "one", approved)
                .await
                .unwrap(),
            crate::nats_session::hitl::already_decided(&raw, "one", approved).unwrap()
        );
    }
    for prompt in [0, 1, 2, 4] {
        let start = effective.partition_point(|(seq, _)| *seq <= prompt);
        assert_eq!(
            approval::parked(&plan, prompt).await.unwrap(),
            crate::interaction_checkpoint::guard::log_is_parked(&effective[start..])
        );
    }
    for round in 1..=plan.cut().upper_sequence() {
        for request in [3, round] {
            let reference = ApprovalRef {
                invocation_id: "unused".into(),
                tool_round_seq: round,
                request_seq: request,
                tool_call_id: "one".into(),
            };
            assert_eq!(
                approval::decision(&plan, &reference).await.unwrap(),
                crate::nats_session::hitl::ApprovalRequest::from(&reference)
                    .decision_with_note(&raw)
                    .unwrap()
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn equal_stamp_approval_rounds_keep_exact_and_legacy_selection_distinct() {
    let (_server, session, log) = fixture("approval-edit-rounds").await;
    for row in [
        message("root", MessageRole::User, "root"),
        calls("one"),
        request("one"),
    ] {
        log.append_event_async(&row).await.unwrap();
    }
    let replacement = [
        calls("one"),
        request("one"),
        decision(false),
        calls("one"),
        request("one"),
        decision(true),
    ];
    log.append_event_async(&edit(2, 3, &replacement))
        .await
        .unwrap();
    check_edited_controls(&session, &log).await;
    let plan = session.observer_plan().await.unwrap();
    assert!(approval::already_decided(&plan, "one", true).await.unwrap());
    assert_eq!(
        approval::decision(
            &plan,
            &ApprovalRef {
                invocation_id: "unused".into(),
                tool_round_seq: 4,
                request_seq: 4,
                tool_call_id: "one".into()
            }
        )
        .await
        .unwrap(),
        Some((false, Some("original".into())))
    );
    log.append_event_async(&SessionLogEntry::Rewind { after_seq: 1 })
        .await
        .unwrap();
    check_edited_controls(&session, &log).await;
}

fn selected_handoff() -> SessionLogEntry {
    SessionLogEntry::ToolResults {
        results: vec![harnx_core::session::ToolOutput {
            id: Some("handoff".into()),
            name: "target_session_handoff".into(),
            output: json!({}),
            markdown: None,
            content: vec![],
            user_surfaces: vec![],
            switch_agent: Some(harnx_core::tool::SwitchAgentData {
                agent: "target".into(),
                prompt: "continue".into(),
                session_id: None,
                tool_call_id: Some("handoff".into()),
            }),
            coalesce_key: None,
        }],
        handoff_selection: Some("handoff".into()),
        timestamp: None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn parked_handoff_and_interaction_state_match_after_clear_and_nonmonotonic_edits() {
    let (_server, session, log) = fixture("approval-parked").await;
    for row in [
        message("root", MessageRole::User, "root"),
        calls("one"),
        interaction(),
        selected_handoff(),
        SessionLogEntry::Clear,
    ] {
        log.append_event_async(&row).await.unwrap();
        check_edited_controls(&session, &log).await;
    }
    // Replacements occur before surviving lower-sequence rows, not in sequence order.
    log.append_event_async(&edit(
        2,
        3,
        &[calls("one"), interaction(), SessionLogEntry::Unknown],
    ))
    .await
    .unwrap();
    check_edited_controls(&session, &log).await;
    log.append_event_async(&edit(5, 5, &[selected_handoff()]))
        .await
        .unwrap();
    check_edited_controls(&session, &log).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interaction_recovery_matches_conflict_and_all_round_terminal_boundaries() {
    let (_server, session, log) = fixture("interaction-outcomes").await;
    let response = InteractionResponse {
        action: "approve".into(),
        data: Default::default(),
        note: None,
    };
    for row in [
        message("root", MessageRole::User, "root"),
        calls("one"),
        interaction(),
        SessionLogEntry::InteractionResponse {
            request_seq: 3,
            interaction_id: "interaction".into(),
            tool_call_id: "one".into(),
            response: response.clone(),
            fence_token: 1,
        },
    ] {
        log.append_event_async(&row).await.unwrap();
    }
    for boundary in [
        SessionLogEntry::ToolResults {
            results: vec![],
            handoff_selection: None,
            timestamp: None,
        },
        SessionLogEntry::cancel_request("stop".into(), "test".into()),
        SessionLogEntry::Clear,
    ] {
        check_interaction(&session, &log, &response).await;
        log.append_event_async(&boundary).await.unwrap();
        check_interaction(&session, &log, &response).await;
        log.append_event_async(&SessionLogEntry::Rewind { after_seq: 4 })
            .await
            .unwrap();
    }
}

async fn check_interaction(
    session: &NatsSession,
    log: &NatsSessionLog,
    response: &InteractionResponse,
) {
    let plan = session.observer_plan().await.unwrap();
    let effective = harnx_core::session_reconstruct::apply_log_mutations_nats(
        &log.load_events_latest_async().await.unwrap(),
    )
    .unwrap();
    for action in ["approve", "reject"] {
        let response = InteractionResponse {
            action: action.into(),
            ..response.clone()
        };
        for log_tail in [0, plan.cut().upper_sequence()] {
            let actual = NatsSession::observed_interaction_outcome(
                &plan,
                "interaction",
                3,
                &response,
                log_tail,
            )
            .await
            .unwrap()
            .1;
            let expected = crate::nats_session::interaction_decision::evaluate_interaction_outcome(
                &effective,
                "interaction",
                3,
                &response,
                log_tail,
            );
            assert_eq!(actual, expected);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn watched_cancel_distinguishes_timeout_from_manual_cancel() {
    let (_server, session, log) = fixture("cancel-outcomes").await;
    let timeout = crate::TimeoutTerminal {
        scope: crate::TimeoutScope::OuterRun,
        deadline: chrono::Utc::now(),
        run_id: "run".into(),
        invocation_id: "invocation".into(),
    }
    .message();
    for reason in ["manual cancel".to_string(), timeout] {
        let prompt = log
            .append_event_async(&message("prompt", MessageRole::User, "input"))
            .await
            .unwrap();
        log.append_event_async(&SessionLogEntry::cancel_request(
            "test".into(),
            reason.clone(),
        ))
        .await
        .unwrap();
        let plan = session.observer_plan().await.unwrap();
        let error = plan.terminal_error_for_prompt(prompt).await.unwrap();
        assert_eq!(
            error.is_some(),
            crate::parse_timeout_terminal(&reason).is_some()
        );
    }
}
