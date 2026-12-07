//! Differential tests keep snapshot's second pass distinct from worker replay.
use super::fixture::*;
use anyhow::Result;
use harnx_core::{
    message::{Message, MessageRole},
    session::{Session, SessionLogEntry},
    transcript_view::default_view,
};
use harnx_runtime::{
    nats_session_log::{
        load_session_from_entries_with_metadata as replay,
        load_session_from_entries_with_metadata_preserving_pending as replay_active,
    },
    observer_replay::{EntrySource, ProjectionPlan},
};
use std::sync::Arc;

fn calls(id: Option<&str>) -> SessionLogEntry {
    serde_json::from_value(serde_json::json!({"type":"tool_calls", "calls":[{"name":"read","id":id,"arguments":{"path":"large payload stays durable"}}], "text":"<think>\nreason\n</think>\ncall"})).unwrap()
}
fn results(id: Option<&str>) -> SessionLogEntry {
    serde_json::from_value(serde_json::json!({"type":"tool_results", "results":[{"name":"read", "id":id,"output":{"value":"output"}}]})).unwrap()
}
fn without_generated_id(mut message: Message) -> serde_json::Value {
    message.id = None;
    serde_json::to_value(message).unwrap()
}

async fn check(fixture: &Fixture, pending: bool, ignore_system: bool) -> Result<ProjectionPlan> {
    let replay_fn = if pending { replay_active } else { replay };
    let raw = fixture.log.load_events_async().await?;
    let base = Session {
        agent_instructions: if ignore_system {
            "configured instructions".into()
        } else {
            String::new()
        },
        ..Default::default()
    };
    let view = default_view(&raw)?;
    let expected = replay_fn(&view.entries, "projection", base.clone());
    let plan =
        ProjectionPlan::prepare(Arc::new(fixture.plan().await?), pending, ignore_system).await;
    assert_eq!(expected.is_err(), plan.is_err());
    let plan = plan?;
    let expected = expected?;
    let mut reader = plan.reader();
    let mut messages = Vec::new();
    for group in plan.groups() {
        let actual = plan.read_group(*group, &mut reader).await?;
        assert_eq!(reader.cached_record_count(), 1);
        messages.push(without_generated_id(actual.message));
    }
    assert_eq!(
        messages,
        expected
            .messages
            .into_iter()
            .map(without_generated_id)
            .collect::<Vec<_>>()
    );
    let worker = replay_fn(&raw, "projection", base.clone());
    let tokens = plan.context_tokens(&base.model).await;
    let warnings = plan
        .warning_messages("projection")
        .map(|warnings| warnings.collect::<Vec<_>>());
    match worker {
        Ok(worker) => {
            assert_eq!(tokens?, worker.tokens());
            assert_eq!(warnings?, worker.replay_warnings);
        }
        Err(_) => {
            assert!(tokens.is_err());
            assert!(warnings.is_err());
        }
    }
    Ok(plan)
}

#[tokio::test]
async fn nats_observer_projection_matches_both_replay_contracts_nested_edits_and_rewinds(
) -> Result<()> {
    let fixture = Fixture::new().await?;
    fixture
        .append(&[
            user("first"),
            user("second"),
            edit(
                2,
                2,
                &[edit(
                    1,
                    1,
                    &[
                        user("nested winner"),
                        SessionLogEntry::Rewind { after_seq: 3 },
                    ],
                )],
            ),
        ])
        .await?;
    let plan = check(&fixture, false, false).await?;
    assert!(plan
        .entries()
        .iter()
        .any(|entry| matches!(entry.source, EntrySource::NestedReplacement { .. })));
    check(&fixture, true, true).await?;
    Ok(())
}

#[tokio::test]
async fn nats_observer_projection_tool_queue_clear_compress_warnings_and_last_message_tokens(
) -> Result<()> {
    let fixture = Fixture::new().await?;
    let entries = vec![
        message(Some("system"), MessageRole::System, "system"),
        user("prompt"),
        calls(Some("one")),
        user("queued body"),
        SessionLogEntry::cancel_request("cancel".into(), "user".into()),
        results(Some("one")),
        results(Some("one")),
        results(Some("orphan")),
        compress("summary"),
        results(Some("one")), // full worker duplicate set survives Compress
        message(
            None,
            MessageRole::Assistant,
            "<think>\nlast think-tag rule\n</think>\nanswer",
        ),
        SessionLogEntry::Clear,
        calls(None),
        user("queued trailing body"),
    ];
    for entry in entries {
        fixture.append(&[entry]).await?;
        for pending in [false, true] {
            for ignore_system in [false, true] {
                check(&fixture, pending, ignore_system).await?;
            }
        }
    }
    Ok(())
}

#[tokio::test]
async fn nats_observer_projection_raw_context_tokens_reset_and_model_mismatch() -> Result<()> {
    let fixture = Fixture::new().await?;
    for entry in [
        user("prompt"),
        serde_json::from_value(
            serde_json::json!({"type":"turn_end","through_seq":1,"fence_token":1,"context_tokens":{"model":"provider-model","session_model":"","tokens":100,"message_estimate":5,"request_estimate":10}}),
        )?,
        message(
            None,
            MessageRole::Assistant,
            "<think>\nreason\n</think>\nanswer",
        ),
        SessionLogEntry::Rewind { after_seq: 99 }, // even invalid raw mutation resets accounting
    ] {
        fixture.append(&[entry]).await?;
        check(&fixture, false, false).await?;
    }
    Ok(())
}

#[tokio::test]
async fn nats_observer_projection_snapshot_precompaction_unknown_is_not_worker_validation(
) -> Result<()> {
    let fixture = Fixture::new().await?;
    fixture
        .append(&[
            SessionLogEntry::Unknown,
            compress("summary"),
            user("visible"),
        ])
        .await?;
    check(&fixture, false, false).await?;
    Ok(())
}

#[tokio::test]
async fn nats_observer_projection_pending_queue_retains_only_references_independent_of_body_size(
) -> Result<()> {
    let mut sizes = Vec::new();
    for body in ["small".to_owned(), "queued-body-sentinel-".repeat(10_000)] {
        let fixture = Fixture::new().await?;
        let mut entries = vec![calls(Some("pending"))];
        entries.extend((0..20).map(|_| user(&body)));
        fixture.append(&entries).await?;
        let plan = ProjectionPlan::prepare(Arc::new(fixture.plan().await?), true, false).await?;
        assert_eq!(plan.groups().len(), 21);
        let metadata = serde_json::to_vec(plan.entries())?;
        assert!(!String::from_utf8_lossy(&metadata).contains("queued-body-sentinel-"));
        sizes.push(metadata.len());
        let mut reader = plan.reader();
        for group in plan.groups() {
            let message = plan.read_group(*group, &mut reader).await?;
            drop(message);
            assert_eq!(reader.cached_record_count(), 1);
        }
        reader.clear();
        assert_eq!(reader.cached_record_count(), 0);
    }
    assert_eq!(
        sizes[0], sizes[1],
        "pending queue metadata must not scale with user-message bodies"
    );
    Ok(())
}
