//! Compacted sessions: `advance` reuses archive bounds recorded during scan, so
//! polling reads only rows after the previous cut (D-26).

use super::super::{assert_parity, fixture::*};
use anyhow::{Context, Result};
use futures_util::StreamExt;
use harnx_runtime::{
    nats_session_log::{stream_name_for_session, NatsSessionLog},
    nats_session_metadata::session_log_location,
    observer_replay::ReplayPlan,
    session_log_layout::{CohortLocation, SessionLogLayout},
};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// Forwards every intercepted `MSG.GET` to the broker and records which of
/// the session's rows it read: a legacy read's `seq`, or the entry number a
/// cohort read returned. A cohort tail probe, which every append and cut
/// makes, and a neighbour session's reads are not recorded. It also records
/// each row a consumer delivers from the session's log, which a second
/// subscription sees as the reader does.
struct ReadLog {
    seqs: Arc<Mutex<Vec<RowRead>>>,
    forwarded: Arc<AtomicUsize>,
    client: async_nats::Client,
    /// Each marker [`Self::take`] sends, once the delivery tap has seen it.
    markers: tokio::sync::mpsc::UnboundedReceiver<()>,
    tasks: [tokio::task::JoinHandle<()>; 2],
}

impl Drop for ReadLog {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

/// One read of a row of the session, in the order the reads happened.
#[derive(Clone, Copy, PartialEq)]
enum RowRead {
    /// A `MSG.GET` returned the row.
    Got(u64),
    /// A consumer delivered the row.
    Delivered(u64),
}

/// The subject [`ReadLog::take`] marks the end of the reads so far on.
const MARKER: &str = "replay.reads.marker";

/// Which row of the session a forwarded read asked for or returned.
fn row_read(
    location: Option<&CohortLocation>,
    request: &serde_json::Value,
    reply: &[u8],
) -> Option<u64> {
    let Some(location) = location else {
        return request["seq"].as_u64();
    };
    if request["last_by_subj"].as_str() == Some(location.entries_filter().as_str()) {
        return None;
    }
    let reply: serde_json::Value = serde_json::from_slice(reply).ok()?;
    location.entry_number(reply["message"]["subject"].as_str()?)
}

/// Which row of the session a consumer delivered: a legacy row's stream
/// sequence, or a cohort entry's number, from its subject.
fn row_delivered(
    location: Option<&CohortLocation>,
    stream: &str,
    message: async_nats::Message,
    js: &async_nats::jetstream::Context,
) -> Option<u64> {
    let message = async_nats::jetstream::Message {
        message,
        context: js.clone(),
    };
    let info = message.info().ok()?;
    if info.stream != stream {
        return None;
    }
    match location {
        Some(location) => location.entry_number(message.subject.as_str()),
        None => Some(info.stream_sequence),
    }
}

impl ReadLog {
    async fn start(fixture: &Fixture) -> Result<Self> {
        let location = session_log_location(&fixture.metadata)?;
        let client = fixture.js.client();
        let mut requests = client.subscribe("replay.get").await?;
        let mut deliveries = client.subscribe(">").await?;
        client.flush().await?;
        let seqs = Arc::new(Mutex::new(Vec::new()));
        let forwarded = Arc::new(AtomicUsize::new(0));
        let (recorded, counted) = (seqs.clone(), forwarded.clone());
        let forwarder = {
            let (client, location) = (client.clone(), location.clone());
            tokio::spawn(async move {
                while let Some(request) = requests.next().await {
                    counted.fetch_add(1, Ordering::SeqCst);
                    let args: serde_json::Value =
                        serde_json::from_slice(&request.payload).unwrap_or_default();
                    let answer = client
                        .request("replay.passthrough", request.payload)
                        .await
                        .expect("passthrough read");
                    if let Some(row) = row_read(location.as_ref(), &args, &answer.payload) {
                        recorded.lock().unwrap().push(RowRead::Got(row));
                    }
                    client
                        .publish(request.reply.expect("raw read reply"), answer.payload)
                        .await
                        .expect("forward raw read");
                }
            })
        };
        let (marked, markers) = tokio::sync::mpsc::unbounded_channel();
        let (recorded, stream, js) = (
            seqs.clone(),
            log_stream(&fixture.metadata)?,
            fixture.js.clone(),
        );
        let tap = tokio::spawn(async move {
            while let Some(message) = deliveries.next().await {
                if message.subject.as_str() == MARKER {
                    let _ = marked.send(());
                } else if let Some(row) = row_delivered(location.as_ref(), &stream, message, &js) {
                    recorded.lock().unwrap().push(RowRead::Delivered(row));
                }
            }
        });
        Ok(Self {
            seqs,
            forwarded,
            client,
            markers,
            tasks: [forwarder, tap],
        })
    }

    /// How many reads were intercepted, whatever they asked for.
    fn forwarded(&self) -> usize {
        self.forwarded.load(Ordering::SeqCst)
    }

    /// The rows read since the last call, sorted, once per read. A cohort
    /// forward read gets its first entry by subject and its consumer then
    /// delivers that entry first, so a delivery straight after a get of the
    /// same row is that one read; any other repeat is a row read again. The
    /// get is recorded before the reader receives it, so before it opens
    /// the consumer. A marker sent on the readers' connection after their
    /// reads reaches the tap after every delivery they received.
    async fn take(&mut self) -> Vec<u64> {
        self.client.publish(MARKER, "".into()).await.unwrap();
        self.client.flush().await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(10), self.markers.recv())
            .await
            .expect("the marker arrives")
            .expect("the tap runs");
        let reads = std::mem::take(&mut *self.seqs.lock().unwrap());
        let mut rows: Vec<u64> = reads
            .iter()
            .enumerate()
            .filter_map(|(index, read)| match *read {
                RowRead::Got(row) => Some(row),
                RowRead::Delivered(row) => {
                    let first_of_page = index > 0 && reads[index - 1] == RowRead::Got(row);
                    (!first_of_page).then_some(row)
                }
            })
            .collect();
        rows.sort_unstable();
        rows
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
    polling_never_rereads_the_archive(SessionLogLayout::Legacy).await
}

/// The same on a cohort session whose neighbour appends between every one of
/// its entries: the reads are of this session's entry numbers alone.
#[tokio::test]
async fn nats_observer_replay_polling_a_compacted_cohort_session_never_rereads_its_archive(
) -> Result<()> {
    polling_never_rereads_the_archive(SessionLogLayout::Cohort).await
}

/// Append `entries`, each after a row of the neighbour's when there is one.
async fn append_interleaved(
    fixture: &Fixture,
    neighbour: Option<&NatsSessionLog>,
    entries: &[harnx_core::session::SessionLogEntry],
) -> Result<()> {
    for entry in entries {
        if let Some(neighbour) = neighbour {
            neighbour.append_event_async(&user("neighbour")).await?;
        }
        fixture.append(std::slice::from_ref(entry)).await?;
    }
    Ok(())
}

async fn polling_never_rereads_the_archive(log_layout: SessionLogLayout) -> Result<()> {
    let fixture = Fixture::with_layout(true, log_layout).await?;
    let neighbour = match log_layout {
        SessionLogLayout::Cohort => Some(fixture.neighbour().await?),
        _ => None,
    };
    let neighbour = neighbour.as_ref();
    // A cohort append reads the tail through the gate, so forward from the
    // start and count only the reads after the appends.
    let mut reads = ReadLog::start(&fixture).await?;
    append_interleaved(
        &fixture,
        neighbour,
        &[user("one"), user("two"), compress("first"), user("three")],
    )
    .await?;
    reads.take().await;
    let mut plan = fixture.plan().await?;
    assert_eq!(
        reads.take().await,
        [1, 2, 3, 4],
        "discovery reads each row once"
    );
    assert_eq!(
        plan.metadata().compaction.as_ref().unwrap().compaction_seq,
        3
    );

    // Steady-state polls and refreshes of an unchanged cut read no rows.
    for _ in 0..5 {
        advance(&fixture, &mut plan).await?;
    }
    assert_eq!(reads.take().await, Vec::<u64>::new());
    let marker = plan.metadata().compaction.clone().unwrap();
    assert_eq!((marker.from_seq, marker.to_seq), (1, 2));

    // New rows after the boundary: only the suffix is read, and the reused
    // bounds still produce the layout a fresh discovery would.
    append_interleaved(&fixture, neighbour, &[turn_end(4)]).await?;
    advance(&fixture, &mut plan).await?;
    assert_eq!(reads.take().await, [5]);
    let fresh = fixture.plan().await?;
    reads.take().await;
    assert_eq!(layout(&plan), layout(&fresh));

    // A new compaction moves the boundary. Its bounds come from the rows
    // already scanned, so the previous archive is still not reread.
    append_interleaved(
        &fixture,
        neighbour,
        &[user("four"), compress("second"), user("five")],
    )
    .await?;
    advance(&fixture, &mut plan).await?;
    assert_eq!(reads.take().await, [6, 7, 8]);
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
    reads.take().await;
    assert_eq!(layout(&plan), layout(&fresh));

    // Editing out the newer marker makes the older one the boundary again.
    append_interleaved(&fixture, neighbour, &[edit(7, 7, &[])]).await?;
    advance(&fixture, &mut plan).await?;
    assert_eq!(reads.take().await, [9]);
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
    advanced_layout_matches_discovery(SessionLogLayout::Legacy).await
}

/// The same on a cohort session whose neighbour appends between every one of
/// its entries.
#[tokio::test]
async fn nats_observer_replay_advanced_cohort_layout_matches_discovery_after_every_append(
) -> Result<()> {
    advanced_layout_matches_discovery(SessionLogLayout::Cohort).await
}

async fn advanced_layout_matches_discovery(log_layout: SessionLogLayout) -> Result<()> {
    let fixture = Fixture::with_layout(false, log_layout).await?;
    let neighbour = match log_layout {
        SessionLogLayout::Cohort => Some(fixture.neighbour().await?),
        _ => None,
    };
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
        append_interleaved(&fixture, neighbour.as_ref(), &[entry]).await?;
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

#[tokio::test]
async fn nats_observer_replay_cohort_interception_routes_the_shared_streams_reads() -> Result<()> {
    let fixture = Fixture::with_layout(true, SessionLogLayout::Cohort).await?;
    // A cohort append reads the tail, so the reads are forwarded first.
    let reads = ReadLog::start(&fixture).await?;
    fixture.append(&[user("one"), user("two")]).await?;
    let appended = reads.forwarded();
    assert!(appended > 0, "the appends' tail reads were intercepted");
    let plan = fixture.plan().await?;
    assert_eq!(plan.raw().len(), 2);
    assert!(
        reads.forwarded() > appended,
        "discovery's reads were intercepted"
    );
    Ok(())
}
