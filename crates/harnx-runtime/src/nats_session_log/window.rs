//! Bounded physical reads over the durable JetStream session log (plan #1550
//! Task 4): one-page scans with record and byte caps, scan progress that
//! survives purged ranges, and single-entry lookup for continuation reads.
//! Every read here is pure — nothing creates, appends or repairs.

use super::cohort::{self, CohortEntry};
use super::{deserialize_entry, NatsSessionLog, READ_TIMEOUT};
use crate::session_log_layout::CohortLocation;
use anyhow::{Context, Result};
use async_nats::jetstream::{self, stream::LastRawMessageErrorKind};
use bytes::Bytes;
use harnx_core::session::SessionLogEntry;
use std::ops::ControlFlow;
use tokio::time::timeout;

/// A single page examines at most this many physical sequences, including holes.
pub const SCAN_RECORD_LIMIT: usize = 1_000;

/// A single page reads at most this many raw payload bytes. A single entry
/// can still exceed the remaining budget (it is bounded by the broker's own
/// max payload), so the cap stops the scan *after* including the entry that
/// crosses the limit.
pub const SCAN_BYTE_LIMIT: usize = 8 * 1024 * 1024;

/// One physically bounded page of durable log entries, ascending by entry
/// number. Returned by [`NatsSessionLog::load_window_async`]; the entry
/// number is the source index every bounded-read continuation refers to.
#[derive(Debug, Default)]
pub struct LogWindow {
    /// Entries in ascending entry-number order, source index retained.
    pub entries: Vec<(u64, SessionLogEntry)>,
    /// Highest entry number this scan examined (included entry or confirmed
    /// gap), when the log had any entry in the requested range.
    pub scanned_through: Option<u64>,
    /// True when the scan stopped on a cap while the requested range extends
    /// beyond the scanned position, so the next page resumes at
    /// `scanned_through + 1` without gaps or duplicates.
    pub capped: bool,
    /// Raw payload bytes counted towards [`SCAN_BYTE_LIMIT`] so far.
    scanned_bytes: usize,
}

/// One durable entry the scan accepted, with its raw payload size for
/// byte-cap accounting.
struct ScannedEntry {
    sequence: u64,
    payload_len: usize,
    entry: SessionLogEntry,
}

impl LogWindow {
    /// Raw bytes decoded by this page; at most the byte budget plus one record.
    pub fn scanned_bytes(&self) -> usize {
        self.scanned_bytes
    }

    /// Record a scanned entry. `capped` flips on when the byte cap is crossed
    /// while the requested range continues past this sequence.
    fn push(&mut self, scanned: ScannedEntry, range_end: u64) {
        self.scanned_bytes += scanned.payload_len;
        let sequence = scanned.sequence;
        self.entries.push((scanned.sequence, scanned.entry));
        self.scanned_through = Some(sequence);
        self.capped = self.scanned_bytes >= SCAN_BYTE_LIMIT && sequence < range_end;
    }

    /// Record a cohort entry, numbered by its subject, and stop the walk on
    /// either cap while the range continues past it.
    fn take_cohort_entry(
        &mut self,
        loc: &CohortLocation,
        entry: CohortEntry,
        range_end: u64,
    ) -> Result<ControlFlow<()>> {
        let payload_len = entry.payload.len();
        let (number, entry) = cohort::decode(loc, entry)?;
        self.push(
            ScannedEntry {
                sequence: number,
                payload_len,
                entry,
            },
            range_end,
        );
        if self.entries.len() >= SCAN_RECORD_LIMIT && number < range_end {
            self.capped = true;
        }
        Ok(if self.capped {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        })
    }
}

impl NatsSessionLog {
    /// Read one physically bounded page of durable entries numbered
    /// `[index_min, index_max]` (inclusive; `None` = unbounded). Never loads
    /// the whole log: the scan stops after [`SCAN_RECORD_LIMIT`] records or
    /// [`SCAN_BYTE_LIMIT`] raw payload bytes, whichever comes first, and the
    /// returned [`LogWindow`] says whether the log continues beyond the
    /// scanned position. Pure read; no activation or replay side effects.
    pub async fn load_window_async(
        &self,
        index_min: Option<u64>,
        index_max: Option<u64>,
    ) -> Result<LogWindow> {
        self.read_by_layout(
            self.optional_read(),
            |stream| self.legacy_window(stream, index_min, index_max),
            move |loc| async move { cohort_window(&self.jetstream, &loc, index_min, index_max).await },
        )
        .await
    }

    async fn legacy_window(
        &self,
        stream: Option<jetstream::stream::Stream>,
        index_min: Option<u64>,
        index_max: Option<u64>,
    ) -> Result<LogWindow> {
        let Some(mut stream) = stream else {
            return Ok(LogWindow::default());
        };
        match self.scan_bounds(&mut stream, index_min, index_max).await? {
            Some(range) => self.scan_window(&stream, range).await,
            None => Ok(LogWindow::default()),
        }
    }

    /// Fetch one durable entry by its entry number (the bounded read's
    /// continuation selector). `None` when there is no such entry: a missing
    /// log, a purged range or a gap. Pure read.
    pub async fn load_entry_async(&self, index: u64) -> Result<Option<SessionLogEntry>> {
        self.read_by_layout(
            self.optional_read(),
            |stream| self.legacy_entry(stream, index),
            move |loc| async move {
                match cohort::entry(&self.jetstream, &loc, index).await? {
                    Some(entry) => Ok(Some(Some(cohort::decode(&loc, entry)?.1))),
                    // Only a prefix with no entries at all needs the metadata again.
                    None => Ok(cohort::tail(&self.jetstream, &loc).await?.map(|_| None)),
                }
            },
        )
        .await
    }

    async fn legacy_entry(
        &self,
        stream: Option<jetstream::stream::Stream>,
        index: u64,
    ) -> Result<Option<SessionLogEntry>> {
        let Some(stream) = stream else {
            return Ok(None);
        };
        match fetch_scan_entry(&stream, index, &self.session_id).await? {
            ScanFetch::Missing => Ok(None),
            ScanFetch::Entry { sequence, payload } => {
                window_entry(&payload, sequence, &self.session_id).map(Some)
            }
        }
    }

    /// The stream's actual bounds intersected with the requested inclusive
    /// range. `None` when the stream holds no message in the range.
    async fn scan_bounds(
        &self,
        stream: &mut jetstream::stream::Stream,
        index_min: Option<u64>,
        index_max: Option<u64>,
    ) -> Result<Option<ScanRange>> {
        let info = stream.info().await.with_context(|| {
            format!(
                "Failed to inspect JetStream log stream '{}' for session '{}'",
                self.stream_name, self.session_id
            )
        })?;
        if info.state.messages == 0 {
            return Ok(None);
        }
        let start = index_min.unwrap_or(1).max(info.state.first_sequence).max(1);
        let end = index_max.unwrap_or(u64::MAX).min(info.state.last_sequence);
        Ok((end >= start).then_some(ScanRange { start, end }))
    }

    /// Walk the inclusive range under the scan caps. Purged sequences are
    /// confirmed gaps, not errors, and still advance scan progress.
    pub(super) async fn scan_window(
        &self,
        stream: &jetstream::stream::Stream,
        range: ScanRange,
    ) -> Result<LogWindow> {
        let mut window = LogWindow::default();
        for (examined, seq) in (range.start..=range.end).enumerate() {
            if examined >= SCAN_RECORD_LIMIT {
                window.capped = true;
                break;
            }
            match fetch_scan_entry(stream, seq, &self.session_id).await? {
                ScanFetch::Missing => window.scanned_through = Some(seq),
                ScanFetch::Entry { sequence, payload } => {
                    let entry = window_entry(&payload, sequence, &self.session_id)?;
                    window.push(
                        ScannedEntry {
                            sequence,
                            payload_len: payload.len(),
                            entry,
                        },
                        range.end,
                    );
                    if window.capped {
                        break;
                    }
                }
            }
        }
        Ok(window)
    }
}

/// A cohort session's page: the same caps and fields, over entry numbers;
/// `None` when the prefix holds no entries.
async fn cohort_window(
    js: &jetstream::Context,
    loc: &CohortLocation,
    index_min: Option<u64>,
    index_max: Option<u64>,
) -> Result<Option<LogWindow>> {
    let Some(tail) = cohort::tail(js, loc).await? else {
        return Ok(None);
    };
    cohort_window_through(js, loc, tail.number, index_min, index_max).await
}

/// The page for a log whose tail was entry `tail` when it was read. A walk
/// that ends without a cap has examined every number up to the range's end,
/// and a number it didn't take is a lost entry. One that stopped short ran
/// over a prefix emptied since the tail was read, or emptied behind the
/// record's back and written again: it answers `None`, so the caller reads
/// the record again instead of moving a cursor past entries nobody examined.
pub(super) async fn cohort_window_through(
    js: &jetstream::Context,
    loc: &CohortLocation,
    tail: u64,
    index_min: Option<u64>,
    index_max: Option<u64>,
) -> Result<Option<LogWindow>> {
    let range = ScanRange {
        start: index_min.unwrap_or(1),
        end: index_max.unwrap_or(u64::MAX).min(tail),
    };
    cohort_window_admitting(js, loc, range, |_| Ok(())).await
}

/// [`cohort_window_through`] over `range` (entry numbers, `end` at most the
/// tail), refusing the page when `admit` rejects any entry it would take.
/// Observers use it to fail on an entry written under another incarnation
/// instead of returning it.
pub(super) async fn cohort_window_admitting(
    js: &jetstream::Context,
    loc: &CohortLocation,
    range: ScanRange,
    admit: impl Fn(&CohortEntry) -> Result<()>,
) -> Result<Option<LogWindow>> {
    let (start, end) = (range.start.max(1), range.end);
    if end < start {
        return Ok(Some(LogWindow::default()));
    }
    let mut window = LogWindow::default();
    let walked = cohort::walk(js, loc, start, end, |entry| {
        admit(&entry)?;
        window.take_cohort_entry(loc, entry, end)
    })
    .await?;
    if window.capped {
        return Ok(Some(window));
    }
    if walked == cohort::Walked::Short {
        return Ok(None);
    }
    window.scanned_through = Some(end);
    Ok(Some(window))
}

/// Inclusive durable-sequence range a scan should walk.
pub(super) struct ScanRange {
    pub(super) start: u64,
    pub(super) end: u64,
}

/// Outcome of looking up one durable sequence during a scan.
pub(super) enum ScanFetch {
    Entry {
        sequence: u64,
        payload: Bytes,
    },
    /// The sequence was removed (retention/limits), leaving a gap.
    Missing,
}

pub(super) async fn fetch_scan_entry(
    stream: &jetstream::stream::Stream,
    seq: u64,
    session_id: &str,
) -> Result<ScanFetch> {
    match timeout(READ_TIMEOUT, stream.get_raw_message(seq)).await {
        Ok(Ok(raw)) => {
            anyhow::ensure!(raw.sequence == seq, "Unexpected observer stream sequence: requested {seq}, got {}", raw.sequence);
            Ok(ScanFetch::Entry { sequence: raw.sequence, payload: raw.payload })
        },
        Ok(Err(error)) if error.kind() == LastRawMessageErrorKind::NoMessageFound => {
            Ok(ScanFetch::Missing)
        }
        Ok(Err(error)) => Err(error).with_context(|| {
            format!(
                "Failed to read JetStream session log for session '{session_id}' at stream sequence {seq}"
            )
        }),
        Err(_) => Err(anyhow::anyhow!(
            "Timed out after {READ_TIMEOUT:?} reading JetStream session log for session \
             '{session_id}' at stream sequence {seq}"
        )),
    }
}

pub(super) fn window_entry(
    payload: &[u8],
    sequence: u64,
    session_id: &str,
) -> Result<SessionLogEntry> {
    deserialize_entry(payload).with_context(|| {
        format!(
            "Failed to deserialize session log entry for session '{session_id}' \
             at stream sequence {sequence}"
        )
    })
}
