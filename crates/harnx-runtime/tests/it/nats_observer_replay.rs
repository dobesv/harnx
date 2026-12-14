//! Required real-NATS differential observer replay tests (no capability skips).

mod fixture;
mod projection;
mod resources;

use anyhow::Result;
use fixture::*;
use harnx_core::{
    message::MessageRole,
    session::{CompactOutcome, SessionLogEntry},
    session_reconstruct::apply_log_mutations_nats,
    transcript_view::{self, ViewEntry},
};
use harnx_runtime::{
    observer_replay::{EntrySource, ReplayPlan},
    session_log_layout::SessionLogLayout,
};

async fn assert_parity(fixture: &Fixture) -> Result<ReplayPlan> {
    let plan = fixture.plan().await?;
    let raw = fixture.log.load_events_async().await?;
    let expected = apply_log_mutations_nats(&raw)?;
    let view = transcript_view::default_view(&raw)?;
    let mut reader = plan.reader();
    let mut actual = Vec::new();
    for descriptor in plan.effective() {
        actual.push((
            descriptor.sequence(),
            reader.read_descriptor(descriptor).await?,
        ));
        assert_eq!(reader.cached_record_count(), 1);
    }
    assert_eq!(actual, expected);
    assert_eq!(&actual[plan.metadata().default_view_start..], view.entries);
    let layout = plan.metadata().compaction.as_ref();
    assert_eq!(
        layout.map(|m| (
            m.compaction_seq,
            m.from_seq,
            m.to_seq,
            m.kept_count,
            m.earlier_compaction
        )),
        view.compaction.as_ref().map(|m| (
            m.compaction_seq,
            m.from_seq,
            m.to_seq,
            m.kept_count,
            m.earlier_compaction
        ))
    );
    assert_eq!(
        plan.pending_prompt_sequence(),
        harnx_core::session_reconstruct::pending_prompt_seq(&raw)
    );
    assert_eq!(
        plan.latest_prompt_sequence(),
        harnx_core::session_reconstruct::latest_prompt_seq(&expected)
    );
    Ok(plan)
}

#[tokio::test]
async fn nats_observer_replay_logical_order_rewind_and_invalid_targets() -> Result<()> {
    let fixture = Fixture::new().await?;
    fixture
        .append(&[
            user("one"),
            user("two"),
            edit(1, 1, &[user("a"), user("b")]),
        ])
        .await?;
    let plan = assert_parity(&fixture).await?;
    assert_eq!(
        plan.effective()
            .iter()
            .map(ViewEntry::sequence)
            .collect::<Vec<_>>(),
        [3, 3, 2]
    );
    assert!(matches!(
        plan.effective()[1].source,
        EntrySource::Replacement {
            edit_seq: 3,
            ordinal: 1
        }
    ));
    // Existing target, but backwards in logical order; then absent/reversed ranges.
    for entry in [
        edit(2, 3, &[user("not applied")]),
        edit(99, 100, &[]),
        edit(3, 2, &[]),
        SessionLogEntry::Rewind { after_seq: 99 },
    ] {
        fixture.append(&[entry]).await?;
        assert_eq!(assert_parity(&fixture).await?.effective().len(), 3);
    }
    fixture
        .append(&[SessionLogEntry::Rewind { after_seq: 2 }])
        .await?;
    let plan = assert_parity(&fixture).await?;
    assert_eq!(
        plan.effective()
            .iter()
            .map(ViewEntry::sequence)
            .collect::<Vec<_>>(),
        [2]
    );
    Ok(())
}

#[tokio::test]
async fn nats_observer_replay_malformed_original_ordinals_and_nonrecursive_mutations() -> Result<()>
{
    let fixture = Fixture::new().await?;
    let documents = vec![
        "[ invalid yaml".into(),
        serde_yaml::to_string(&user("replacement"))?,
        serde_yaml::to_string(&SessionLogEntry::Rewind { after_seq: 999 })?,
        serde_yaml::to_string(&SessionLogEntry::Unknown)?,
        serde_yaml::to_string(&turn_end(1))?,
        serde_yaml::to_string(&edit(1, 1, &[]))?,
    ];
    fixture
        .append(&[
            user("original"),
            SessionLogEntry::EditEntries {
                from: 1,
                to: 1,
                replacements: documents,
            },
        ])
        .await?;
    let plan = assert_parity(&fixture).await?;
    assert_eq!(
        plan.effective().len(),
        5,
        "replacement commands/control/Unknown remain rows, not recursively executed"
    );
    assert_eq!(
        plan.effective()[0].source,
        EntrySource::Replacement {
            edit_seq: 2,
            ordinal: 1
        }
    );
    fixture.append(&[edit(2, 2, &[])]).await?;
    assert!(
        assert_parity(&fixture).await?.effective().is_empty(),
        "first from through last to deletes all shared-sequence replacements"
    );
    Ok(())
}

#[tokio::test]
async fn nats_observer_replay_compaction_edits_raw_prefix_ancestry_and_clear() -> Result<()> {
    compaction_edits_raw_prefix_ancestry_and_clear(SessionLogLayout::Legacy).await
}

#[tokio::test]
async fn nats_observer_replay_cohort_compaction_edits_raw_prefix_ancestry_and_clear() -> Result<()>
{
    compaction_edits_raw_prefix_ancestry_and_clear(SessionLogLayout::Cohort).await
}

async fn compaction_edits_raw_prefix_ancestry_and_clear(layout: SessionLogLayout) -> Result<()> {
    let fixture = Fixture::with_layout(false, layout).await?;
    let entries = [
        user("one"),
        user("two"),
        edit(1, 1, &[compress("edited marker"), user("edited kept")]),
        compress("raw marker"),
        turn_end(2),
        edit(
            3,
            3,
            &[user("later edit must not rewrite raw marker ancestry")],
        ),
        user("after"),
        compress("second raw marker"),
        SessionLogEntry::Clear,
        user("after clear"),
        // Edit out last compaction: the preceding raw marker reappears.
        edit(8, 8, &[]),
        // Edit in a newer logical boundary: it has no browse-back marker.
        edit(7, 7, &[compress("new replacement marker"), user("last")]),
    ];
    for entry in entries {
        fixture.append(&[entry]).await?;
        let plan = assert_parity(&fixture).await?;
        if plan.cut().upper_sequence() == 5 {
            let marker = plan.metadata().compaction.as_ref().unwrap();
            assert_eq!(
                (
                    marker.from_seq,
                    marker.to_seq,
                    marker.kept_count,
                    marker.earlier_compaction
                ),
                (2, 3, Some(0), None)
            );
        }
        if plan.cut().upper_sequence() == 10 {
            let marker = plan.metadata().compaction.as_ref().unwrap();
            assert_eq!(marker.earlier_compaction, Some(4));
            assert!(
                plan.default_view().iter().any(|entry| matches!(
                    entry.kind,
                    harnx_runtime::observer_replay::EntryKind::Clear
                )),
                "Clear belongs to replay, not premature view trimming"
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn nats_observer_replay_immediate_successor_receipts_and_retention_holes() -> Result<()> {
    for (successor, zero) in [
        (turn_end(1), true),
        (
            SessionLogEntry::compact_result("receipt", CompactOutcome::Compacted),
            true,
        ),
        (user("not a receipt"), false),
    ] {
        let fixture = Fixture::new().await?;
        fixture
            .append(&[user("archived"), compress("summary"), successor])
            .await?;
        assert_eq!(
            assert_parity(&fixture)
                .await?
                .metadata()
                .compaction
                .as_ref()
                .unwrap()
                .kept_count,
            zero.then_some(0)
        );
        fixture.stream().await?.delete_message(3).await?;
        fixture.append(&[turn_end(1)]).await?;
        assert_eq!(
            assert_parity(&fixture)
                .await?
                .metadata()
                .compaction
                .as_ref()
                .unwrap()
                .kept_count,
            None,
            "a later receipt across a physical gap proves nothing"
        );
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_observer_replay_across_physical_and_byte_pages_with_fixed_cut() -> Result<()> {
    across_physical_and_byte_pages_with_fixed_cut(SessionLogLayout::Legacy, false).await
}

/// Entry numbers, not the shared stream's sequences, bound a cohort cut and
/// its pages.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_observer_replay_cohort_across_physical_and_byte_pages_with_fixed_cut() -> Result<()> {
    across_physical_and_byte_pages_with_fixed_cut(SessionLogLayout::Cohort, false).await
}

/// A neighbour session's entries between every one of this session's leave
/// the pages, their caps and the cut bounded by this session's entries alone:
/// none of the neighbour's rows or bytes count, and each page resumes after
/// the last entry it read, not at the stream sequence of that entry's number.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_observer_replay_cohort_pages_skip_an_interleaved_neighbours_entries() -> Result<()> {
    across_physical_and_byte_pages_with_fixed_cut(SessionLogLayout::Cohort, true).await
}

async fn across_physical_and_byte_pages_with_fixed_cut(
    layout: SessionLogLayout,
    interleave_neighbour: bool,
) -> Result<()> {
    let fixture = Fixture::with_layout(false, layout).await?;
    let mut entries = vec![user("before pages"); 1_003];
    entries.push(edit(1, 2, &[user("old rows replaced after page boundary")]));
    entries.push(compress("page-spanning archive"));
    for _ in 0..10 {
        entries.push(user(&"x".repeat(900_000)));
    }
    // A small row after the last large one, so the final byte-capped page
    // ends with a row still to read.
    entries.push(user("after the byte-capped pages"));
    if interleave_neighbour {
        let neighbour = fixture.neighbour().await?;
        for entry in &entries {
            neighbour
                .append_event_async(&user(&"n".repeat(1_000)))
                .await?;
            fixture.append(std::slice::from_ref(entry)).await?;
        }
        neighbour
            .append_event_async(&user("neighbour tail"))
            .await?;
    } else {
        fixture.append(&entries).await?;
    }
    let cut = fixture.cut().await?;
    fixture.append(&[user("later row outside H")]).await?;
    let plan = ReplayPlan::discover(cut.clone()).await?;
    assert_eq!(plan.cut().upper_sequence(), entries.len() as u64);
    let raw = fixture.log.load_events_async().await?;
    let oracle = transcript_view::default_view(&raw[..entries.len()])?;
    let mut reader = plan.reader();
    for (descriptor, (seq, entry)) in plan.default_view().iter().zip(&oracle.entries) {
        assert_eq!(descriptor.sequence(), *seq);
        assert_eq!(&reader.read_descriptor(descriptor).await?, entry);
    }
    assert_eq!(plan.default_view().len(), oracle.entries.len());
    assert_eq!(cut.upper_sequence(), entries.len() as u64);
    Ok(())
}

#[tokio::test]
async fn nats_observer_replay_raw_unknown_preflight_and_empty_cut() -> Result<()> {
    let fixture = Fixture::new().await?;
    let empty = fixture.plan().await?;
    empty.validate_canonical()?;
    assert!(empty.raw().is_empty());
    fixture
        .append(&[
            user("prompt"),
            turn_end(1),
            SessionLogEntry::Unknown,
            edit(1, 1, &[]),
        ])
        .await?;
    let plan = assert_parity(&fixture).await?;
    assert_eq!(plan.metadata().attention_sequence, 2);
    assert!(plan
        .validate_canonical()
        .unwrap_err()
        .to_string()
        .contains("unsupported or legacy entry"));
    assert!(
        plan.metadata().has_raw_unknown,
        "raw unknown cannot be hidden by later rewrites"
    );
    Ok(())
}

#[tokio::test]
async fn nats_observer_replay_prompt_identity_and_control_queries() -> Result<()> {
    let fixture = Fixture::new().await?;
    fixture
        .append(&[
            message(Some("prompt"), MessageRole::User, "go"),
            turn_end(1),
            message(Some("prompt"), MessageRole::User, "compaction copy"),
            message(
                Some("hook-context-v1-context"),
                MessageRole::User,
                "nonexecutable",
            ),
            message(Some("new-prompt"), MessageRole::User, "pending"),
            approval("c", "details stay durable"),
            approval("c", "second"),
            SessionLogEntry::HitlApprovalDecision {
                tool_call_id: "c".into(),
                approved: true,
                note: None,
                fence_token: 1,
            },
        ])
        .await?;
    let plan = assert_parity(&fixture).await?;
    assert_eq!(plan.pending_prompt_sequence(), Some(5));
    assert_eq!(
        plan.prompt_sources("prompt").collect::<Vec<_>>(),
        [EntrySource::Raw(1), EntrySource::Raw(3)]
    );
    assert_eq!(
        plan.raw_terminal_for_prompt(1).unwrap().source,
        EntrySource::Raw(2)
    );
    assert!(plan.raw_terminal_for_prompt(5).is_none());
    assert_eq!(plan.pending_approval_sources(), [EntrySource::Raw(6)]);
    assert_eq!(plan.control_sources().count(), 3);
    assert_eq!(plan.metadata().attention_sequence, 7);
    Ok(())
}
