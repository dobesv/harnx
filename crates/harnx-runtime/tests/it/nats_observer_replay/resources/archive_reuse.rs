//! Compacted sessions: `advance` reuses archive bounds recorded during scan, so
//! polling reads only rows after the previous cut (D-26).

use super::super::{assert_parity, fixture::*};
use anyhow::{Context, Result};
use futures_util::StreamExt;
use harnx_runtime::{nats_session_log::stream_name_for_session, observer_replay::ReplayPlan};
use std::sync::{Arc, Mutex};

/// Forwards every intercepted `MSG.GET` to the broker and records its `seq`.
struct ReadLog {
    seqs: Arc<Mutex<Vec<u64>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for ReadLog {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl ReadLog {
    async fn start(fixture: &Fixture) -> Result<Self> {
        let client = fixture.js.client();
        let mut requests = client.subscribe("replay.get").await?;
        client.flush().await?;
        let seqs = Arc::new(Mutex::new(Vec::new()));
        let recorded = seqs.clone();
        let task = tokio::spawn(async move {
            while let Some(request) = requests.next().await {
                let args: serde_json::Value =
                    serde_json::from_slice(&request.payload).unwrap_or_default();
                if let Some(seq) = args["seq"].as_u64() {
                    recorded.lock().unwrap().push(seq);
                }
                let answer = client
                    .request("replay.passthrough", request.payload)
                    .await
                    .expect("passthrough read");
                client
                    .publish(request.reply.expect("raw read reply"), answer.payload)
                    .await
                    .expect("forward raw read");
            }
        });
        Ok(Self { seqs, task })
    }

    fn take(&self) -> Vec<u64> {
        std::mem::take(&mut *self.seqs.lock().unwrap())
    }
}

/// Layout state that must match a fresh discovery of the same cut.
fn layout(plan: &ReplayPlan) -> impl PartialEq + std::fmt::Debug {
    let metadata = plan.metadata();
    (
        metadata.compaction.clone(),
        metadata.archives.clone(),
        metadata.default_view_start,
        plan.effective()
            .iter()
            .map(|row| row.source)
            .collect::<Vec<_>>(),
    )
}

async fn advance(fixture: &Fixture, plan: &mut ReplayPlan) -> Result<()> {
    plan.advance(fixture.cut().await?).await
}

#[tokio::test]
async fn nats_observer_replay_polling_a_compacted_session_never_rereads_its_archive() -> Result<()>
{
    let fixture = Fixture::configured(true).await?;
    fixture
        .append(&[user("one"), user("two"), compress("first"), user("three")])
        .await?;
    let reads = ReadLog::start(&fixture).await?;
    let mut plan = fixture.plan().await?;
    let mut discovery = reads.take();
    discovery.sort_unstable();
    assert_eq!(discovery, [1, 2, 3, 4], "discovery reads each row once");
    assert_eq!(
        plan.metadata().compaction.as_ref().unwrap().compaction_seq,
        3
    );

    // Steady-state polls and refreshes of an unchanged cut read no rows.
    for _ in 0..5 {
        advance(&fixture, &mut plan).await?;
    }
    assert_eq!(reads.take(), Vec::<u64>::new());
    let marker = plan.metadata().compaction.clone().unwrap();
    assert_eq!((marker.from_seq, marker.to_seq), (1, 2));

    // New rows after the boundary: only the suffix is read, and the reused
    // bounds still produce the layout a fresh discovery would.
    fixture.append(&[turn_end(4)]).await?;
    advance(&fixture, &mut plan).await?;
    assert_eq!(reads.take(), [5]);
    let fresh = fixture.plan().await?;
    reads.take();
    assert_eq!(layout(&plan), layout(&fresh));

    // A new compaction moves the boundary. Its bounds come from the rows
    // already scanned, so the previous archive is still not reread.
    fixture
        .append(&[user("four"), compress("second"), user("five")])
        .await?;
    advance(&fixture, &mut plan).await?;
    assert_eq!(reads.take(), [6, 7, 8]);
    let marker = plan.metadata().compaction.clone().unwrap();
    assert_eq!(
        (
            marker.compaction_seq,
            marker.from_seq,
            marker.earlier_compaction
        ),
        (7, 4, Some(3))
    );
    let fresh = fixture.plan().await?;
    reads.take();
    assert_eq!(layout(&plan), layout(&fresh));

    // Editing out the newer marker makes the older one the boundary again.
    fixture.append(&[edit(7, 7, &[])]).await?;
    advance(&fixture, &mut plan).await?;
    assert_eq!(reads.take(), [9]);
    assert_eq!(
        plan.metadata().compaction.as_ref().unwrap().compaction_seq,
        3
    );
    let fresh = fixture.plan().await?;
    assert_eq!(layout(&plan), layout(&fresh));
    Ok(())
}

#[tokio::test]
async fn nats_observer_replay_advanced_layout_matches_discovery_after_every_append() -> Result<()> {
    let fixture = Fixture::new().await?;
    let entries = [
        compress("leading marker"),
        user("one"),
        user("two"),
        edit(2, 2, &[compress("edited marker"), user("edited kept")]),
        compress("raw marker"),
        turn_end(3),
        user("after"),
        compress("second raw marker"),
        edit(8, 8, &[]),
        edit(7, 7, &[compress("new replacement marker"), user("last")]),
        compress("third raw marker"),
    ];
    let mut advanced: Option<ReplayPlan> = None;
    for entry in entries {
        fixture.append(&[entry]).await?;
        let fresh = assert_parity(&fixture).await?;
        let plan = match advanced.as_mut() {
            Some(plan) => {
                advance(&fixture, plan).await?;
                plan
            }
            None => advanced.insert(fresh.clone()),
        };
        assert_eq!(
            layout(plan),
            layout(&fresh),
            "at {}",
            fresh.cut().upper_sequence()
        );
    }
    Ok(())
}

#[tokio::test]
async fn nats_observer_replay_recreated_stream_rejects_reused_layout() -> Result<()> {
    let fixture = Fixture::new().await?;
    fixture
        .append(&[user("old"), user("old two"), compress("old marker")])
        .await?;
    let mut plan = fixture.plan().await?;
    let before = layout(&plan);
    fixture
        .js
        .delete_stream(stream_name_for_session(&fixture.metadata.storage_key()))
        .await?;
    // Same storage key and metadata, new stream: positions repeat but the
    // archive bounds of the old incarnation must not carry over.
    fixture
        .append(&[user("new"), compress("new marker"), user("new kept")])
        .await?;
    let error = advance(&fixture, &mut plan)
        .await
        .err()
        .context("advance must not cross incarnations")?;
    assert!(
        format!("{error:#}").contains("changed"),
        "unexpected error: {error:#}"
    );
    assert_eq!(layout(&plan), before, "failed advance keeps the prior plan");
    let fresh = assert_parity(&fixture).await?;
    let marker = fresh.metadata().compaction.clone().unwrap();
    assert_eq!(
        (marker.compaction_seq, marker.from_seq, marker.to_seq),
        (2, 1, 1)
    );
    Ok(())
}
