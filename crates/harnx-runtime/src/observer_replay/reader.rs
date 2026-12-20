//! One raw record cache over a read-ahead of the pinned log; replacement
//! YAML is parsed only on demand.
//!
//! A pass over a plan's descriptors asks for records mostly in log order,
//! so the reader keeps one forward read open and takes each record from it
//! instead of fetching records one at a time. The records it takes are not
//! rechecked against the session's metadata record: the cut was validated
//! when it was captured, and a session deleted and created again during a
//! pass may fail the pass or let it show the old log until it is reloaded.
//! The checks the log itself allows still run: a cohort entry's
//! incarnation and a legacy stream's creation time.

use super::{EntryDescriptor, EntrySource};
use crate::nats_session_log::{
    ForwardRead, ObserverCut, FORWARD_BATCH_BYTES, FORWARD_BATCH_MESSAGES,
};
use anyhow::{ensure, Context, Result};
use futures_util::future::BoxFuture;
use harnx_core::session::SessionLogEntry;

pub struct SourceReader {
    cut: ObserverCut,
    cached: Option<(u64, SessionLogEntry)>,
    /// The forward read the next records in log order come from.
    ahead: Option<ForwardRead>,
    /// The last miss was a point read past a long gap after the read-ahead.
    skipped_ahead: bool,
    /// The record the last miss read by number.
    last_point: Option<u64>,
    /// The last miss was a point read a short step past the one before it.
    stepping: bool,
}

/// Where a missed record comes from.
enum Fetch {
    /// From the read-ahead, dropping the entries before it.
    Ahead,
    /// A new read-ahead that starts at the record.
    Restart,
    /// One read by number; the read-ahead stays where it is.
    Point,
}

impl SourceReader {
    pub(super) fn new(cut: ObserverCut) -> Self {
        Self {
            cut,
            cached: None,
            ahead: None,
            skipped_ahead: false,
            last_point: None,
            stepping: false,
        }
    }

    /// At most one raw record/edit remains cached, besides the entries the
    /// read-ahead holds: at most one batch, [`FORWARD_BATCH_MESSAGES`]
    /// entries and [`FORWARD_BATCH_BYTES`] bytes, or one larger entry. Returned payload belongs to caller; release it
    /// before resolving more groups. A large edit and one parsed replacement
    /// set the working-set floor.
    pub async fn read(&mut self, source: EntrySource) -> Result<SessionLogEntry> {
        let seq = source.sequence();
        if !self
            .cached
            .as_ref()
            .is_some_and(|(cached, _)| *cached == seq)
        {
            // Evict before awaiting: cancellation never retains both records.
            self.cached = None;
            let entry = self.fetch(seq).await?;
            if log::log_enabled!(target: "harnx_observer_resources", log::Level::Debug) {
                let bytes = super::resources::serialized_bytes(&entry)?;
                let (ahead_records, ahead_bytes) = self.read_ahead_held();
                log::debug!(target: "harnx_observer_resources", "observer_resource cache_records=1 decoded_record_bytes={bytes} read_ahead_records={ahead_records} read_ahead_bytes={ahead_bytes} read_ahead_record_limit={FORWARD_BATCH_MESSAGES} read_ahead_byte_limit={FORWARD_BATCH_BYTES}");
            }
            self.cached = Some((seq, entry));
        }
        let (_, entry) = self
            .cached
            .as_ref()
            .context("Observer source cache empty")?;
        match source {
            EntrySource::Raw(_) => Ok(entry.clone()),
            EntrySource::Replacement { ordinal, .. } => replacement(entry, ordinal),
            EntrySource::NestedReplacement {
                outer_ordinal,
                inner_ordinal,
                ..
            } => {
                let outer = replacement(entry, outer_ordinal)?;
                replacement(&outer, inner_ordinal)
            }
        }
    }

    /// Check source classification on refetch. Callers must use descriptors
    /// belonging to this reader's owning plan.
    pub async fn read_descriptor(
        &mut self,
        descriptor: &EntryDescriptor,
    ) -> Result<SessionLogEntry> {
        let entry = self.read(descriptor.source).await?;
        // Generated IDs use the owning plan's seed; only source metadata is
        // compared here, never regenerated on refetch.
        let kind = super::descriptor::classify_kind(&entry);
        let worker_written = entry.fence_token().is_some_and(|fence| fence > 0)
            || matches!(entry, SessionLogEntry::ToolResults { .. });
        ensure!(
            kind == descriptor.kind
                && entry.timestamp() == descriptor.timestamp
                && worker_written == descriptor.worker_written,
            "Observer source descriptor changed"
        );
        Ok(entry)
    }

    /// The decoded record cached, if any, plus the entries the read-ahead
    /// holds that it hasn't handed out.
    // qual:api -- exposes the record cache and read-ahead resource contract.
    pub fn cached_record_count(&self) -> usize {
        usize::from(self.cached.is_some()) + self.read_ahead_held().0
    }

    /// The size of the entries the read-ahead holds, as the broker counts
    /// them.
    // qual:api -- exposes the read-ahead's byte bound for resource checks.
    pub fn read_ahead_bytes(&self) -> usize {
        self.read_ahead_held().1
    }

    fn read_ahead_held(&self) -> (usize, usize) {
        self.ahead.as_ref().map_or((0, 0), ForwardRead::held)
    }

    /// Release the cached record and the read-ahead, ending the pass.
    pub fn clear(&mut self) {
        self.cached = None;
        self.ahead = None;
        self.skipped_ahead = false;
        self.last_point = None;
        self.stepping = false;
    }

    /// Record `seq`, from the read-ahead where the pass is moving forward.
    /// Type-erased: auto-trait checks through the consumer's concrete future
    /// overflow rustc's recursion limit in crates that call this one.
    fn fetch(&mut self, seq: u64) -> BoxFuture<'_, Result<SessionLogEntry>> {
        Box::pin(async move {
            ensure!(
                seq > 0 && seq <= self.cut.upper_sequence(),
                "Entry outside observer cut"
            );
            let fetch = self.plan(seq);
            let point = matches!(fetch, Fetch::Point);
            self.skipped_ahead = point
                && self
                    .ahead
                    .as_ref()
                    .is_some_and(|ahead| seq > ahead.scanned_through() + 1);
            self.stepping = point && self.last_point.is_some_and(|last| short_step(last, seq));
            self.last_point = point.then_some(seq);
            match fetch {
                Fetch::Point => self.cut.read_pinned_entry(seq).await,
                Fetch::Restart => {
                    // Drop the old read before opening another, so at most
                    // one consumer is open.
                    self.ahead = None;
                    self.ahead = Some(self.cut.read_forward(seq - 1).await?);
                    self.pull(seq).await
                }
                Fetch::Ahead => self.pull(seq).await,
            }
        })
    }

    /// A reader often reads one record, or a few far apart, and is dropped,
    /// so a miss with no read-ahead is read by number. A miss that shows the
    /// reader moving forward starts a read-ahead: a miss on the record after
    /// the last one read by number, or the third of three misses in a row
    /// that are each a short step past the one before. That holds behind an
    /// open read-ahead too: a pass that went back to records the read-ahead
    /// passed reads forward again from there.
    ///
    /// Ahead of the read-ahead, a pass that leaves out a few records, such as
    /// a transcript leaving out turn ends, reads through them. A record past
    /// a long gap is most likely an edit record that a pass in effective
    /// order reaches before the records it edits around, so the first one is
    /// read alone, even from inside the batch the read-ahead holds: reading
    /// through to it would throw away the records the pass comes back for.
    /// A second long gap in a row says the pass really skipped part of the
    /// log. It reads through records the read-ahead already holds, and past
    /// them the read-ahead starts over there. An edit record only a short gap
    /// ahead is read through instead; the pass then goes back for the records
    /// after the edit and reads forward from there as above.
    fn plan(&self, seq: u64) -> Fetch {
        let forward = self
            .last_point
            .is_some_and(|last| seq == last + 1 || (self.stepping && short_step(last, seq)));
        let Some(ahead) = &self.ahead else {
            return if forward {
                Fetch::Restart
            } else {
                Fetch::Point
            };
        };
        let scanned = ahead.scanned_through();
        if seq <= scanned {
            if forward {
                Fetch::Restart
            } else {
                Fetch::Point
            }
        } else if short_step(scanned, seq) || (self.skipped_ahead && seq <= held_through(ahead)) {
            Fetch::Ahead
        } else if !self.skipped_ahead {
            Fetch::Point
        } else {
            Fetch::Restart
        }
    }

    /// Take entries from the read-ahead up to `seq`. One that ends first,
    /// or steps over `seq`, leaves the record to a read by number, which
    /// reports a record that is gone.
    async fn pull(&mut self, seq: u64) -> Result<SessionLogEntry> {
        if let Some(ahead) = &mut self.ahead {
            loop {
                match ahead.next().await {
                    Ok(Some(next)) if next.number == seq => return Ok(next.entry),
                    Ok(Some(next)) if next.number < seq => {}
                    Ok(_) => break,
                    Err(error) => {
                        // A failed read gives nothing more; the next miss
                        // starts another.
                        self.ahead = None;
                        return Err(error);
                    }
                }
            }
        }
        self.cut.read_pinned_entry(seq).await
    }
}

/// How far ahead of the read-ahead a pass may skip and still read through the
/// records in between. It is deliberately not the batch size: reading through
/// costs every skipped entry's bytes, so a wider batch must not widen it.
const READ_THROUGH_GAP: u64 = 64;

/// The read-ahead holds every record numbered after its last one through at
/// least this. Entries are numbered without gaps in a cohort log; a legacy
/// stream's holes only push the held records further on.
fn held_through(ahead: &ForwardRead) -> u64 {
    ahead.scanned_through() + ahead.held().0 as u64
}

/// `to` is past `from` by no more than [`READ_THROUGH_GAP`].
fn short_step(from: u64, to: u64) -> bool {
    to > from && to - from <= READ_THROUGH_GAP
}

fn replacement(entry: &SessionLogEntry, ordinal: usize) -> Result<SessionLogEntry> {
    let SessionLogEntry::EditEntries { replacements, .. } = entry else {
        anyhow::bail!("Observer replacement source is not an edit");
    };
    let document = replacements
        .get(ordinal)
        .context("Observer replacement document missing")?;
    serde_yaml::from_str(document).context("Observer replacement document no longer decodes")
}
