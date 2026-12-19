use super::*;
use crate::history_projection::{project_message_with_ids, HistoryRuntimeNotes};
use ag_ui_core::types::message::Message as AgUiMessage;
use harnx_core::{
    message::MessageRole,
    timing_identity::{MilestoneCoverage, TimingReceipt},
};

fn receipt(coverage: u32) -> String {
    let receipt = TimingReceipt::new(
        "2026-11-13T06:00:00Z".parse().unwrap(),
        "inv".into(),
        MilestoneCoverage::from_bits(coverage),
        2,
    );
    format!("[Runtime note] ⏱ v1 {}", receipt.to_json())
}

fn fixture_rows() -> Vec<(SessionLogEntry, Option<String>)> {
    let subagent = "[Runtime note] Started sub-agent 'agent' in session child.";
    let compact = "Sub-agent 'agent' started (session child)";
    let timing = format!(
        "{} | elapsed: 5m, remaining: 55m, budget: 60m | secret guidance",
        receipt(3)
    );
    let timing_label = "⏱ 5m elapsed · 55m left of 60m · 50% threshold passed";
    let mut rows = Vec::new();
    for (id, text, label) in [
        (Some("runtime-note-v1-start"), subagent, Some(compact)),
        (Some("d5c2929e-03f6-4ff9-897f-d0669a9e346b"), subagent, None),
        (None, subagent, None),
        (Some("hook-context-v1-hook"), subagent, None),
        (Some("timing-v1-start"), timing.as_str(), Some(timing_label)),
        (
            Some("d5c2929e-03f6-4ff9-897f-d0669a9e346c"),
            timing.as_str(),
            None,
        ),
        (Some("hook-context-v1-timer"), timing.as_str(), None),
        (None, timing.as_str(), Some(timing_label)),
        (None, "[Runtime note] ⏱ v1 {malformed secret}", None),
        (None, "ordinary ID-less private prose\r\n🦀", None),
        (
            Some("runtime-note-v1-future"),
            "[Runtime note] SECRET first line\r\n{\"token\":\"private\"}",
            Some("Runtime note"),
        ),
        (
            Some("runtime-note-v1-malformed"),
            "[Runtime note] Started sub-agent 'SECRET malformed",
            Some("Runtime note"),
        ),
        (
            Some("timing-v1-malformed"),
            "[Runtime note] ⏱ v1 {SECRET broken}",
            Some("Runtime note"),
        ),
    ] {
        rows.push((
            message(id, MessageRole::User, text),
            label.map(str::to_owned),
        ));
    }
    for role in [MessageRole::System, MessageRole::Assistant] {
        rows.push((
            message(Some("runtime-note-v1-nonuser"), role, subagent),
            None,
        ));
    }
    for coverage in 0..16 {
        rows.push((
            message(None, MessageRole::User, &receipt(coverage)),
            Some("Runtime note".into()),
        ));
    }
    let long = format!(
        "[Runtime note] Started sub-agent '{}' in session child.",
        "雪🦀e\u{301}".repeat(60)
    );
    let label = harnx_core::runtime_note::known_summary(&long).unwrap();
    let capped: String = label.chars().take(119).chain(['…']).collect();
    rows.push((
        message(Some("runtime-note-v1-unicode"), MessageRole::User, &long),
        Some(capped),
    ));
    rows.push((
        entry(serde_json::json!({"type":"cancel"})),
        Some("Turn interrupted; incomplete tool calls cancelled".into()),
    ));
    rows.push((
        entry(
            serde_json::json!({"type":"sub_agent_started", "agent":"agent", "session_id":"child"}),
        ),
        Some(compact.into()),
    ));
    rows
}

fn assert_scope(rows: &[AgUiMessage], notes: &HistoryRuntimeNotes, labels: &[Option<String>]) {
    assert_eq!(rows.len(), labels.len());
    assert_eq!(notes.len(), labels.iter().flatten().count());
    for (row, label) in rows.iter().zip(labels) {
        assert_eq!(notes.get(&row.id().to_string()), label.as_ref());
        if let Some(label) = label {
            assert!(matches!(row, AgUiMessage::User { .. }));
            assert!(label.chars().count() <= 120);
        }
    }
}

fn without_ids(rows: &[AgUiMessage]) -> Vec<Value> {
    rows.iter()
        .map(|row| {
            let mut value = serde_json::to_value(row).unwrap();
            value.as_object_mut().unwrap().remove("id");
            value
        })
        .collect()
}

#[tokio::test]
async fn runtime_notes_original_provenance_matches_materialized_streamed_and_archive_nats(
) -> Result<()> {
    let cases = fixture_rows();
    let entries: Vec<_> = cases.iter().map(|(entry, _)| entry.clone()).collect();
    let labels: Vec<_> = cases.into_iter().map(|(_, label)| label).collect();
    let raw = raw(&entries);
    let materialized = HistorySnapshot::from_entries(&raw, &Default::default(), false)?;
    assert_scope(&materialized.messages, &materialized.runtime_notes, &labels);
    let (archived, archive_notes) = crate::session_history::runtime_note_test_projection(&raw)?;
    assert_scope(&archived, &archive_notes, &labels);
    assert_eq!(without_ids(&archived), without_ids(&materialized.messages));

    let mut fixture = Fixture::new(&entries).await?;
    let source = fixture.source(false).await?;
    let mut reader = source.projection.reader();
    let mut streamed = Vec::new();
    let mut stream_notes = HistoryRuntimeNotes::new();
    for (ordinal, group) in source.projection.groups().iter().enumerate() {
        let group = source.projection.read_group(*group, &mut reader).await?;
        assert_eq!(group.is_runtime_note, labels[ordinal].is_some());
        if matches!(
            entries[ordinal],
            SessionLogEntry::Cancel { .. } | SessionLogEntry::SubAgentStarted { .. }
        ) {
            assert_eq!(
                group.message.id.as_deref(),
                Some(group.generated.runtime_note.as_str())
            );
            assert_ne!(group.generated.runtime_note, group.generated.message);
        }
        // Originally ID-less timing rows already have ordinary normalized IDs.
        // Reclassifying these IDs would lose the legacy exception.
        if ordinal == 7 || (15..31).contains(&ordinal) {
            assert!(uuid::Uuid::parse_str(group.message.id.as_deref().unwrap()).is_ok());
        }
        let projected = project_message_with_ids(
            &group.message,
            ordinal,
            Some(&group.generated),
            group.is_runtime_note,
        );
        stream_notes.extend(projected.runtime_note);
        streamed.extend(projected.rows);
    }
    assert_scope(&streamed, &stream_notes, &labels);
    assert_eq!(without_ids(&streamed), without_ids(&materialized.messages));
    // Persisted IDs keep exactly the existing wire mapping on every route.
    for (index, entry) in entries.iter().enumerate() {
        if let SessionLogEntry::Message { id: Some(id), .. } = entry {
            let wire = crate::ag_ui_sync::wire_message_id(id);
            assert_eq!(streamed[index].id(), &wire);
            assert_eq!(archived[index].id(), &wire);
            assert_eq!(materialized.messages[index].id(), &wire);
        }
    }
    // Exercise the actual small-chunk writer: classification changes neither
    // AG-UI row schema nor bytes, and no new companion is exposed by T1.
    let encoded = events(source.hydration_stream(
        SnapshotFeatures::default(),
        None,
        None,
        OutputBudget {
            chunk_bytes: 7,
            queue_slots: 2,
        },
    ))
    .await?;
    let snapshot = encoded
        .iter()
        .find(|event| event["type"] == "MESSAGES_SNAPSHOT")
        .unwrap();
    assert_eq!(snapshot["messages"], serde_json::to_value(&streamed)?);
    assert!(!encoded
        .iter()
        .any(|event| event["name"] == "history_runtime_notes"));
    Ok(())
}

#[tokio::test]
async fn runtime_notes_streamed_wire_units_close_before_adjacent_start_snapshot_nats() -> Result<()>
{
    use crate::transcript_snapshot::tests::runtime_units::{
        assert_closes, assert_unit, open_guard,
    };
    for entries in [
        vec![],
        fixture_rows().into_iter().map(|(entry, _)| entry).collect(),
        vec![entry(
            serde_json::json!({"type":"compress","prompt":"summary"}),
        )],
    ] {
        let mut fixture = Fixture::new(&entries).await?;
        let source = fixture.source(false).await?;
        let mut expected = HistorySnapshot {
            compaction: source.compaction().await?,
            ..Default::default()
        };
        if let Some(marker) = &expected.compaction {
            expected.messages.push(marker.message());
        }
        let mut reader = source.projection.reader();
        for (index, group) in source.projection.groups().iter().enumerate() {
            let group = source.projection.read_group(*group, &mut reader).await?;
            let projected = project_message_with_ids(
                &group.message,
                index,
                Some(&group.generated),
                group.is_runtime_note,
            );
            expected.messages.extend(projected.rows);
            expected.reasoning.extend(projected.reasoning);
            expected.tool_coalesce.extend(projected.tool_coalesce);
            expected.runtime_notes.extend(projected.runtime_note);
        }
        for features in [
            SnapshotFeatures::default(),
            SnapshotFeatures::WITH_HISTORY_REASONING,
            SnapshotFeatures::ALL,
        ] {
            let legacy = events(source.stream(
                features,
                None,
                OutputBudget {
                    chunk_bytes: 7,
                    queue_slots: 2,
                },
            ))
            .await?;
            let materialized = expected.clone().events_for(features);
            let live: Vec<_> = expected
                .clone()
                .live_events()
                .into_iter()
                .flat_map(|event| features.expand_live_event(event))
                .collect();
            assert_eq!(materialized, live);
            let frames = materialized
                .iter()
                .map(crate::ag_ui_events::frame_event)
                .collect::<Result<String, _>>()?;
            let decoded =
                crate::transcript_snapshot::tests::runtime_units::decode_chunks(frames.as_bytes());
            assert_eq!(legacy, decoded);
            assert!(legacy
                .iter()
                .all(|event| event["name"] != "history_snapshot_start"
                    && event["name"] != "history_runtime_notes"));
        }
        for reasoning in [false, true] {
            for coalesce in [false, true] {
                let features = SnapshotFeatures {
                    history_reasoning: reasoning,
                    tool_coalesce: coalesce,
                    runtime_notes: true,
                };
                let guard = Arc::new(std::sync::Mutex::new(open_guard()));
                let encoded = events(source.stream(
                    features,
                    Some(guard.clone()),
                    OutputBudget {
                        chunk_bytes: 7,
                        queue_slots: 2,
                    },
                ))
                .await?;
                assert_closes(&encoded);
                assert_unit(&encoded, &expected, features);
                assert!(guard.lock().unwrap().finalize_open_lifecycles().is_empty());
            }
        }
    }
    Ok(())
}

#[tokio::test]
async fn runtime_notes_attachment_arrays_and_edited_replacements_keep_transport_parity_nats(
) -> Result<()> {
    let text = "[Runtime note] PRIVATE replacement body";
    let entries = vec![
        message(Some("runtime-note-v1-replaced"), MessageRole::User, text),
        SessionLogEntry::EditEntries {
            from: 1,
            to: 1,
            replacements: vec![serde_json::to_string(&message(
                Some("01234567-89ab-4cde-8fab-0123456789ab"),
                MessageRole::User,
                text,
            ))?],
        },
        entry(
            serde_json::json!({"type":"message","id":"runtime-note-v1-array","role":"user","content":[{"type":"text","text":"[Runtime note] PRIVATE array body"},{"type":"image_url","image_url":{"url":"cid:image-note"}}]}),
        ),
    ];
    let raw = raw(&entries);
    let materialized = HistorySnapshot::from_entries(&raw, &Default::default(), false)?;
    let labels = [None, Some("Runtime note".into())];
    assert_scope(&materialized.messages, &materialized.runtime_notes, &labels);
    let (archived, notes) = crate::session_history::runtime_note_test_projection(&raw)?;
    assert_eq!(archived, materialized.messages);
    assert_eq!(notes, materialized.runtime_notes);
    let mut fixture = Fixture::new(&entries).await?;
    let source = fixture.source(false).await?;
    let encoded = events(source.stream(
        SnapshotFeatures::WITH_RUNTIME_NOTES,
        None,
        OutputBudget {
            chunk_bytes: 7,
            queue_slots: 2,
        },
    ))
    .await?;
    crate::transcript_snapshot::tests::runtime_units::assert_unit(
        &encoded,
        &materialized,
        SnapshotFeatures::WITH_RUNTIME_NOTES,
    );
    assert_eq!(
        materialized.messages[0].id().to_string(),
        "01234567-89ab-4cde-8fab-0123456789ab"
    );
    assert_eq!(encoded[1]["messages"][0]["content"], text);
    assert!(encoded[1]["messages"][1]["content"]
        .as_str()
        .unwrap()
        .contains("PRIVATE array body"));
    Ok(())
}
