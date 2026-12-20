use super::*;
use harnx_core::{api_types::CompletionTokenUsage, message::MessageRole};
use serde_json::json;

fn request(id: &str) -> SessionLogEntry {
    entry(
        json!({"type":"interaction_requested","tool_round_seq":2,"tool_call_id":"interactive","interaction_id":id,"producer":"tool","step_path":[],"key":"confirm","kind":"a2ui","payload":{"quoted":"雪 \" \\ \n"},"summary":"confirm?","chain_version":"v1","checkpoint":"checkpoint","fence_token":1}),
    )
}

#[tokio::test]
async fn streamed_controls_preserve_raw_surface_order_and_effective_native_interaction(
) -> Result<()> {
    let entries = vec![
        message(Some("prompt"), MessageRole::User, "prompt"),
        calls("interactive"),
        request("first"),
        request("second"),
        entry(
            json!({"type":"suspension_ready","tool_round_seq":2,"pending":["first","second"],"fence_token":1}),
        ),
        entry(
            json!({"type":"handoff_committed","target_agent":"agent","target_session_id":"session","handoff_tool_call_id":"handoff"}),
        ),
        entry(
            json!({"type":"tool_results","results":[{"name":"read","id":"surface-call","output":{},"user_surfaces":[{"createSurface":{"surfaceId":"surface"},"quoted":"雪 \""}]}]}),
        ),
        entry(
            json!({"type":"surface_action","surface_id":"surface","publish_seq":7,"action":"select","visibility":"note","note_text":"selected","fence_token":1}),
        ),
        // Deleting raw controls doesn't erase surface/handoff hydration.
        SessionLogEntry::EditEntries {
            from: 6,
            to: 8,
            replacements: vec![],
        },
    ];
    let mut fixture = Fixture::new(&entries).await?;
    let source = fixture.source(true).await?;
    let mut actual = events(source.hydration_stream(
        SnapshotFeatures::WITH_HISTORY_REASONING,
        None,
        None,
        OutputBudget {
            chunk_bytes: 1,
            queue_slots: 2,
        },
    ))
    .await?;
    let mut expected = reference(
        &raw(&entries),
        SnapshotFeatures::WITH_HISTORY_REASONING,
        true,
    )?;
    normalize_ids(&mut actual);
    normalize_ids(&mut expected);
    assert_eq!(actual, expected);
    let control_names: Vec<_> = actual
        .iter()
        .filter_map(|event| event["name"].as_str())
        .collect();
    assert_eq!(
        control_names,
        [
            "session_compaction",
            "history_reasoning",
            "a2ui_surface",
            "a2ui_surface",
            "session_handoff",
            "pending_interaction"
        ]
    );
    assert_eq!(actual.last().unwrap()["value"]["interaction_id"], "first");
    assert_eq!(actual.last().unwrap()["value"]["pending_count"], 1);
    Ok(())
}

#[tokio::test]
async fn streamed_usage_context_belongs_only_to_last_raw_turn_end_even_without_usage() -> Result<()>
{
    let mut fixture = Fixture::new(&[message(Some("prompt"), MessageRole::User, "prompt")]).await?;
    let turn_end = |usage| SessionLogEntry::TurnEnd {
        through_seq: 1,
        fence_token: 1,
        timestamp: None,
        usage,
        context_tokens: None,
    };
    let usage = turn_end(Some(CompletionTokenUsage::new(Some(40), Some(20), Some(5))));
    let no_usage = turn_end(None);
    for entry in [usage.clone(), no_usage, usage] {
        fixture.log.append_event_async(&entry).await?;
        let raw = fixture.log.load_events_async().await?;
        let source = fixture.source(false).await?;
        let tokens = source.context_usage(&Default::default()).await?;
        let actual = events(source.hydration_stream(
            SnapshotFeatures::default(),
            Some(tokens.clone()),
            None,
            OutputBudget::default(),
        ))
        .await?;
        let expected: Vec<Value> = crate::ag_ui::control_snapshot_events(&raw, Some(&tokens))
            .into_iter()
            .map(|event| serde_json::to_value(event).unwrap())
            .collect();
        assert_eq!(
            actual
                .into_iter()
                .filter(|e| e["name"] == "usage")
                .collect::<Vec<_>>(),
            expected
        );
    }
    Ok(())
}

#[tokio::test]
async fn initial_warning_sidecars_use_full_worker_replay_not_snapshot_default_view() -> Result<()> {
    let entries = vec![
        results("orphan before compaction"),
        SessionLogEntry::Compress {
            prompt: "summary".into(),
        },
        results("orphan after compaction"),
    ];
    let mut fixture = Fixture::new(&entries).await?;
    let source = fixture.source(false).await?;
    let actual = events(source.hydration_stream(
        SnapshotFeatures::default(),
        None,
        Some("session".into()),
        OutputBudget::default(),
    ))
    .await?;
    let worker = harnx_runtime::nats_session_log::load_session_from_entries_with_metadata(
        &raw(&entries),
        "session",
        Default::default(),
    )?;
    let expected: Vec<Value> = worker
        .replay_warnings
        .into_iter()
        .map(crate::ag_ui_sync::history_warning_event)
        .map(|event| serde_json::to_value(event).unwrap())
        .collect();
    assert_eq!(
        actual
            .into_iter()
            .filter(|e| e["name"] == "session_history_warning")
            .collect::<Vec<_>>(),
        expected
    );
    Ok(())
}

#[tokio::test]
async fn streamed_usage_matches_provider_counts_model_mismatch_and_raw_rewrite_reset() -> Result<()>
{
    let rewrites = vec![
        None,
        Some(SessionLogEntry::Compress {
            prompt: "summary".into(),
        }),
        Some(SessionLogEntry::Clear),
        Some(SessionLogEntry::EditEntries {
            from: 99,
            to: 100,
            replacements: Vec::new(),
        }),
        Some(SessionLogEntry::Rewind { after_seq: 99 }),
    ];
    for rewrite in rewrites {
        let mut entries = vec![
            message(Some("prompt"), MessageRole::User, "prompt"),
            entry(
                serde_json::json!({"type":"turn_end","through_seq":1,"fence_token":1,"usage":{"input_tokens":100,"output_tokens":20,"cached_tokens":0},"context_tokens":{"model":"provider","session_model":"","tokens":100,"message_estimate":5,"request_estimate":10}}),
            ),
            message(
                Some("answer"),
                MessageRole::Assistant,
                "<think>\nreason\n</think>\nanswer",
            ),
        ];
        if let Some(rewrite) = rewrite {
            entries.push(rewrite);
        }
        let mut fixture = Fixture::new(&entries).await?;
        let source = fixture.source(false).await?;
        for model in [
            harnx_core::model::Model::default(),
            harnx_core::model::Model::new("other", "model"),
        ] {
            let base = harnx_core::session::Session {
                model,
                ..Default::default()
            };
            let worker = harnx_runtime::nats_session_log::load_session_from_entries_with_metadata(
                &raw(&entries),
                "session",
                base.clone(),
            )?;
            let tokens = source.context_usage(&base.model).await?;
            assert_eq!(
                tokens.context_tokens,
                crate::ag_ui::UsageContextSnapshot::from_session(&worker).context_tokens
            );
            let actual = events(source.hydration_stream(
                SnapshotFeatures::default(),
                Some(tokens),
                None,
                OutputBudget::default(),
            ))
            .await?;
            let expected: Vec<_> = crate::ag_ui::control_snapshot_events(
                &raw(&entries),
                Some(&crate::ag_ui::UsageContextSnapshot::from_session(&worker)),
            )
            .into_iter()
            .map(|event| serde_json::to_value(event).unwrap())
            .collect();
            assert_eq!(
                actual
                    .into_iter()
                    .filter(|event| event["name"] == "usage")
                    .collect::<Vec<_>>(),
                expected
            );
        }
    }
    Ok(())
}

/// Number of `CONSUMER.CREATE` requests the broker routes while the traffic
/// stays quiet for a moment. It can only undercount, never overcount.
async fn consumer_creates_when_quiet(tap: &mut async_nats::Subscriber) -> usize {
    let mut creates = 0;
    while let Ok(Some(message)) =
        tokio::time::timeout(std::time::Duration::from_millis(400), tap.next()).await
    {
        if message.subject.as_str().contains("CONSUMER.CREATE") {
            creates += 1;
        }
    }
    creates
}

/// Waits for the next `CONSUMER.CREATE`, however slow a loaded machine is.
async fn next_consumer_create(tap: &mut async_nats::Subscriber) -> bool {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while let Some(message) = tap.next().await {
            if message.subject.as_str().contains("CONSUMER.CREATE") {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false)
}

#[tokio::test]
async fn the_snapshot_is_written_before_context_tokens_are_counted() -> Result<()> {
    let entries = vec![
        message(Some("prompt"), MessageRole::User, "prompt"),
        message(
            Some("answer"),
            MessageRole::Assistant,
            &"answer ".repeat(200),
        ),
    ];
    let mut fixture = Fixture::new(&entries).await?;
    let source = fixture.source(false).await?;
    let features = SnapshotFeatures::default();
    let model = harnx_core::model::Model::default();

    // Reference: the same hydration with the figure computed up front.
    let tokens = source.context_usage(&model).await?;
    let mut expected = events(source.hydration_stream(
        features,
        Some(tokens),
        Some("session".into()),
        OutputBudget::default(),
    ))
    .await?;

    let tap_client = async_nats::connect(fixture._server.url()).await?;
    let mut tap = tap_client.subscribe(">").await?;
    tap_client.flush().await?;
    // One-byte chunks and one queue slot hold the producer inside the
    // snapshot event for as long as nothing reads the stream.
    let mut stream = sse_output::produce(
        OutputBudget {
            chunk_bytes: 1,
            queue_slots: 1,
        },
        {
            let source = source.clone();
            let model = model.clone();
            move |writer| async move {
                source
                    .write_hydration_for_model(&writer, features, &model, Some("session".into()))
                    .await
            }
        },
    );
    let while_snapshot_is_unread = consumer_creates_when_quiet(&mut tap).await;
    let mut parser = SnapshotParser::default();
    while let Some(chunk) = stream.next().await {
        parser.push(&chunk?.bytes);
    }
    let token_pass_ran = next_consumer_create(&mut tap).await;
    assert_eq!(
        while_snapshot_is_unread, 0,
        "the token pass ran before the snapshot was read"
    );
    assert!(token_pass_ran, "the token pass never ran");
    let mut actual = parser.events;
    normalize_ids(&mut actual);
    normalize_ids(&mut expected);
    assert_eq!(actual, expected);
    Ok(())
}
