use super::*;
use harnx_core::message::MessageRole;
use serde_json::json;

async fn assert_parity(
    fixture: &mut Fixture,
    raw: &[(u64, SessionLogEntry)],
    pending: bool,
) -> Result<()> {
    let source = fixture.source(pending).await?;
    for features in [
        SnapshotFeatures::default(),
        SnapshotFeatures::WITH_HISTORY_REASONING,
        SnapshotFeatures::WITH_TOOL_COALESCE,
        SnapshotFeatures::ALL,
    ] {
        let mut actual = events(source.hydration_stream(
            features,
            None,
            None,
            OutputBudget {
                chunk_bytes: 7,
                queue_slots: 2,
            },
        ))
        .await?;
        let repeat = events(source.hydration_stream(
            features,
            None,
            None,
            OutputBudget {
                chunk_bytes: 31,
                queue_slots: 1,
            },
        ))
        .await?;
        assert_eq!(
            actual, repeat,
            "same cut assigns stable IDs across every pass and chunk size"
        );
        let mut expected = reference(raw, features, pending)?;
        normalize_ids(&mut actual);
        normalize_ids(&mut expected);
        assert_eq!(actual, expected, "pending={pending}, rows={}", raw.len());
    }
    Ok(())
}

fn keyed_results(id: &str, key: &str) -> SessionLogEntry {
    entry(json!({"type":"tool_results", "results":[
        {"name":"read", "id":id, "output":{"text":"done"}, "coalesce_key":key}
    ]}))
}

#[tokio::test]
async fn streamed_tool_coalesce_companion_matches_reference_with_pending_calls() -> Result<()> {
    let entries = [
        message(Some("user"), MessageRole::User, "wait for the children"),
        calls("a"),
        keyed_results("a", "k1"),
        calls("b"),
        results("b"),
        calls("c"),
        keyed_results("c", "k1"),
        calls("pending"),
    ];
    let mut fixture = Fixture::new(&[]).await?;
    for (index, entry) in entries.iter().enumerate() {
        fixture.log.append_event_async(entry).await?;
        if [1, 3, 5, 7, 8].contains(&(index + 1)) {
            for pending in [false, true] {
                assert_parity(&mut fixture, &raw(&entries[..=index]), pending).await?;
            }
        }
    }
    Ok(())
}

#[tokio::test]
async fn streamed_snapshot_matches_reference_split_trailing_pending_lost_and_runtime_notes(
) -> Result<()> {
    let entries = vec![
        message(Some("user"), MessageRole::User, "quoted \" \\ \n雪🦀"),
        calls("a"),
        message(None, MessageRole::User, "queued user body"),
        entry(json!({"type":"cancel"})),
        results("a"),
        results("a"), // duplicate orphan
        calls("lost"),
        message(
            Some("flush"),
            MessageRole::Assistant,
            "<think>\nreason\n</think>\nanswer",
        ),
        results("orphan"),
        calls("trailing"),
        message(None, MessageRole::User, "queued after trailing call"),
    ];
    let mut fixture = Fixture::new(&[]).await?;
    for (index, entry) in entries.iter().enumerate() {
        fixture.log.append_event_async(entry).await?;
        if [2, 4, 5, 8, 10, 11].contains(&(index + 1)) {
            for pending in [false, true] {
                assert_parity(&mut fixture, &raw(&entries[..=index]), pending).await?;
            }
        }
    }
    Ok(())
}

#[tokio::test]
async fn streamed_snapshot_matches_compaction_summary_role_content_and_clear() -> Result<()> {
    let raw_fixture = crate::transcript_snapshot::tests::fixture(23);
    let mut fixture = Fixture::new(&[]).await?;
    for (seq, entry) in &raw_fixture {
        fixture.log.append_event_async(entry).await?;
        if [3, 6, 11, 16, 23].contains(seq) {
            assert_parity(&mut fixture, &raw_fixture[..*seq as usize], false).await?;
        }
    }
    fixture
        .log
        .append_event_async(&SessionLogEntry::Clear)
        .await?;
    let mut raw = raw_fixture;
    raw.push((24, SessionLogEntry::Clear));
    assert_parity(&mut fixture, &raw, false).await?;
    Ok(())
}

#[tokio::test]
async fn streamed_snapshot_matches_reasoning_attachment_lookup_and_raw_control_order() -> Result<()>
{
    let entries = vec![
        entry(
            json!({"type":"message","id":"image","role":"user","content":[{"type":"text","text":"image 雪"},{"type":"image_url","image_url":{"url":"cid:media:image"}}]}),
        ),
        message(
            Some("thought"),
            MessageRole::Assistant,
            "<think>\nprivate \" 🦀\n</think>\nvisible",
        ),
        entry(
            json!({"type":"hitl_approval_requested","tool_call_id":"approval","summary":"allow 雪?","fence_token":1}),
        ),
        entry(
            json!({"type":"hitl_approval_requested","tool_call_id":"approval","summary":"second","fence_token":1}),
        ),
        entry(
            json!({"type":"hitl_approval_decision","tool_call_id":"approval","approved":true,"fence_token":1}),
        ),
        entry(
            json!({"type":"handoff_committed","target_agent":"agent","target_session_id":"session","handoff_tool_call_id":"handoff"}),
        ),
        entry(
            json!({"type":"turn_end","through_seq":1,"fence_token":1,"usage":{"input_tokens":50,"output_tokens":20,"cached_tokens":0}}),
        ),
        entry(json!({"type":"turn_end","through_seq":1,"fence_token":1})),
        entry(json!({"type":"suspension_ready","tool_round_seq":99,"pending":[],"fence_token":1})),
    ];
    let mut fixture = Fixture::new(&entries).await?;
    assert_parity(&mut fixture, &raw(&entries), false).await?;
    let source = fixture.source(false).await?;
    let mut base = harnx_core::session::Session::default();
    base.model.data_mut().max_input_tokens = Some(12345);
    let actual = source.context_usage(&base.model).await?;
    let session = harnx_runtime::nats_session_log::load_session_from_entries_with_metadata(
        &raw(&entries),
        base.id(),
        base.clone(),
    )?;
    let expected = crate::ag_ui::UsageContextSnapshot::from_session(&session);
    assert_eq!(actual.context_tokens, expected.context_tokens);
    assert_eq!(actual.max_context_tokens, expected.max_context_tokens);
    assert_eq!(actual.context_percent, expected.context_percent);
    Ok(())
}

#[tokio::test]
async fn snapshot_response_arbitrary_chunks_dispatches_once_only_after_array_delimiter(
) -> Result<()> {
    let entries: Vec<_> = (0..20)
        .map(|_| message(None, MessageRole::User, &"quoted \" \\ \n雪🦀".repeat(70)))
        .collect();
    let mut fixture = Fixture::new(&entries).await?;
    let source = fixture.source(false).await?;
    let mut response = response(source.stream(
        SnapshotFeatures::WITH_HISTORY_REASONING,
        None,
        OutputBudget {
            chunk_bytes: 11,
            queue_slots: 1,
        },
    ));
    let mut parser = SnapshotParser::default();
    // Read through the envelope into the first message, then pause mid-array.
    while !parser
        .pending
        .windows(b"MESSAGES_SNAPSHOT".len())
        .any(|b| b == b"MESSAGES_SNAPSHOT")
        || parser.pending.len() < 200
    {
        parser.push(
            &response
                .body_mut()
                .frame()
                .await
                .unwrap()?
                .into_data()
                .unwrap(),
        );
    }
    assert_eq!(
        parser
            .events
            .iter()
            .filter(|v| v["type"] == "MESSAGES_SNAPSHOT")
            .count(),
        0
    );
    tokio::task::yield_now().await;
    while let Some(frame) = response.body_mut().frame().await {
        parser.push(&frame?.into_data().unwrap());
    }
    assert_eq!(
        parser
            .events
            .iter()
            .filter(|v| v["type"] == "MESSAGES_SNAPSHOT")
            .count(),
        1
    );
    assert_eq!(parser.events.last().unwrap()["name"], "history_reasoning");
    assert!(parser.pending.is_empty());
    let mut expected: Vec<Value> =
        HistorySnapshot::from_entries(&raw(&entries), &Default::default(), false)?
            .events_for(SnapshotFeatures::WITH_HISTORY_REASONING)
            .iter()
            .map(|e| serde_json::to_value(e).unwrap())
            .collect();
    normalize_ids(&mut parser.events);
    normalize_ids(&mut expected);
    assert_eq!(parser.events, expected);
    Ok(())
}

#[tokio::test]
async fn streamed_replacement_closes_forwarded_lifecycles_in_existing_order_and_resets_seen_tools(
) -> Result<()> {
    let mut fixture = Fixture::new(&[message(Some("one"), MessageRole::User, "prompt")]).await?;
    let source = fixture.source(false).await?;
    let guard = Arc::new(std::sync::Mutex::new(
        crate::ag_ui_lifecycle::LiveStreamGuard::default(),
    ));
    let id = uuid::Uuid::new_v4().to_string();
    let starts = [
        json!({"type":"TEXT_MESSAGE_START","messageId":id,"role":"assistant"}),
        json!({"type":"STEP_STARTED","stepName":"step"}),
        json!({"type":"TOOL_CALL_START","toolCallId":"tool","toolCallName":"read"}),
        json!({"type":"THINKING_START"}),
        json!({"type":"THINKING_TEXT_MESSAGE_START"}),
    ];
    for start in starts {
        let event = serde_json::from_value(start)?;
        assert!(
            crate::ag_ui_events::frame_guarded_live_event(event, &mut guard.lock().unwrap())
                .is_some()
        );
    }
    let actual = events(source.stream(
        SnapshotFeatures::WITH_HISTORY_REASONING,
        Some(guard.clone()),
        OutputBudget {
            chunk_bytes: 1,
            queue_slots: 2,
        },
    ))
    .await?;
    let names: Vec<_> = actual
        .iter()
        .map(|event| {
            event["name"]
                .as_str()
                .or_else(|| event["type"].as_str())
                .unwrap()
        })
        .collect();
    assert_eq!(
        names,
        [
            "session_compaction",
            "TEXT_MESSAGE_END",
            "STEP_FINISHED",
            "TOOL_CALL_END",
            "THINKING_TEXT_MESSAGE_END",
            "THINKING_END",
            "MESSAGES_SNAPSHOT",
            "history_reasoning"
        ]
    );
    assert!(guard.lock().unwrap().finalize_open_lifecycles().is_empty());
    // A reused provider ID must be accepted again after the snapshot reset.
    let reused = serde_json::from_value(
        json!({"type":"TOOL_CALL_START","toolCallId":"tool","toolCallName":"read"}),
    )?;
    assert!(
        crate::ag_ui_events::frame_guarded_live_event(reused, &mut guard.lock().unwrap()).is_some()
    );
    Ok(())
}

#[tokio::test]
async fn streamed_snapshot_uses_configured_instruction_filter_and_last_duplicate_attachment(
) -> Result<()> {
    let image = || {
        entry(
            json!({"type":"message","id":"duplicate","role":"user","content":[{"type":"image_url","image_url":{"url":"cid:media:image"}}]}),
        )
    };
    let mut entries = vec![
        message(
            Some("system"),
            MessageRole::System,
            "ignored when configured",
        ),
        image(),
        message(Some("duplicate"), MessageRole::User, "last ID has no image"),
    ];
    let mut fixture = Fixture::new(&entries).await?;
    let base = harnx_core::session::Session {
        agent_instructions: "configured instructions".into(),
        ..Default::default()
    };
    for add_image in [false, true] {
        if add_image {
            let image = image();
            fixture.log.append_event_async(&image).await?;
            entries.push(image);
        }
        let source = SnapshotSource::prepare(
            Arc::new(ReplayPlan::discover(fixture.observer.capture_cut().await?).await?),
            false,
            true,
        )
        .await?;
        let features = SnapshotFeatures::WITH_HISTORY_REASONING;
        let mut actual =
            events(source.hydration_stream(features, None, None, OutputBudget::default())).await?;
        let raw = raw(&entries);
        let snapshot = HistorySnapshot::from_entries(&raw, &base, false)?;
        let attachments =
            crate::ag_ui::message_attachment_snapshot_events(&snapshot.messages, &raw);
        let mut expected: Vec<_> = snapshot
            .events_for(features)
            .into_iter()
            .chain(attachments)
            .map(|event| serde_json::to_value(event).unwrap())
            .collect();
        normalize_ids(&mut actual);
        normalize_ids(&mut expected);
        assert_eq!(actual, expected);
        assert_eq!(
            actual
                .iter()
                .filter(|event| event["name"] == "message_attachments")
                .count(),
            if add_image { 3 } else { 0 }
        );
    }
    Ok(())
}
