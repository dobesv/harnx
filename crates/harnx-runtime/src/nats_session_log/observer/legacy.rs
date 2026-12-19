//! Legacy layout: the session's own `SESSION_<hash>` stream, bounded by its
//! physical sequences and pinned to its creation time.

use super::{DurableObserver, ObservedLog, ObserverBounds, ObserverCut, ObserverIdentityLost};
use crate::nats_session_log::{is_stream_not_found, window, READ_TIMEOUT};
use anyhow::{ensure, Context, Result};
use async_nats::jetstream::stream::{Info, Stream};
use harnx_core::session::SessionLogEntry;
use tokio::time::timeout;

impl DurableObserver {
    pub(super) async fn capture_legacy(
        &self,
        through_seq: u64,
    ) -> Result<(Option<ObservedLog>, ObserverBounds)> {
        let info = match self.open_stream().await? {
            Some(stream) => Some(
                timeout(
                    READ_TIMEOUT,
                    stream.info_builder().with_deleted(true).fetch(),
                )
                .await
                .context("Timed out inspecting observer retained tail")??
                .info,
            ),
            None => None,
        };
        self.check_stream(info.as_ref())?;
        let log = info.as_ref().map(|info| ObservedLog::Legacy {
            stream_created_at: info.created,
        });
        let (upper_sequence, retained_tail, retained_entries) = match info {
            Some(info) => {
                let upper = info.state.last_sequence.min(through_seq);
                let tail = retained_tail(&info, upper)?;
                (upper, tail, retained_entries(&info, upper))
            }
            None => (0, 0, 0),
        };
        Ok((
            log,
            ObserverBounds {
                upper_sequence,
                retained_tail,
                retained_entries,
            },
        ))
    }

    pub(super) async fn open_stream(&self) -> Result<Option<Stream>> {
        match timeout(
            READ_TIMEOUT,
            self.log.jetstream.get_stream(&self.log.stream_name),
        )
        .await
        {
            Ok(Ok(stream)) => Ok(Some(stream)),
            Ok(Err(error)) => {
                let error = anyhow::Error::from(error);
                if is_stream_not_found(&error) {
                    Ok(None)
                } else {
                    Err(error).context("Failed to inspect observer stream")
                }
            }
            Err(error) => Err(error).context("Timed out inspecting observer stream"),
        }
    }

    pub(super) fn check_stream(&self, info: Option<&Info>) -> Result<()> {
        match &self.identity.log {
            None => Ok(()),
            Some(ObservedLog::Legacy { stream_created_at }) => {
                ensure!(
                    info.is_some_and(|info| info.created == *stream_created_at),
                    ObserverIdentityLost::StreamChanged
                );
                Ok(())
            }
            Some(ObservedLog::Cohort { .. }) => Err(ObserverIdentityLost::StreamChanged.into()),
        }
    }
}

impl ObserverCut {
    /// The stream is looked up by name without its info, and its creation
    /// time is checked after the read: a name is not a generation, and only
    /// a check after the read says the entry came from the pinned one.
    pub(super) async fn read_legacy_entry(&self, sequence: u64) -> Result<SessionLogEntry> {
        let log = &self.observer.log;
        let stream = timeout(
            READ_TIMEOUT,
            log.jetstream.get_stream_no_info(&log.stream_name),
        )
        .await
        .context("Timed out opening observer stream")?
        .context("Failed to open observer stream")?;
        let fetched = window::fetch_scan_entry(&stream, sequence, log.storage_key()).await;
        let current = self.observer.open_stream().await?;
        self.observer
            .check_stream(current.as_ref().map(Stream::cached_info))?;
        match fetched? {
            // A legacy stream has holes of its own; a deleted entry under the
            // pinned generation is not a changed log.
            window::ScanFetch::Missing => {
                anyhow::bail!("Observer referenced entry {sequence} missing")
            }
            window::ScanFetch::Entry { sequence, payload } => {
                window::window_entry(&payload, sequence, log.storage_key())
            }
        }
    }
}

fn retained_tail(info: &Info, upper_sequence: u64) -> Result<u64> {
    if info.state.messages == 0 || upper_sequence < info.state.first_sequence {
        return Ok(0);
    }
    let deleted = info.state.deleted.as_deref().unwrap_or_default();
    ensure!(
        info.state.deleted_count.unwrap_or(0) == deleted.len() as u64,
        "Incomplete observer deletion metadata"
    );
    // Broker deletion details need not be ordered. Only metadata is sorted;
    // effective transcript order must never be sorted by physical sequence.
    let mut deleted = deleted.to_vec();
    deleted.sort_unstable();
    let mut tail = upper_sequence;
    for sequence in deleted.into_iter().rev() {
        if sequence == tail {
            tail = tail.saturating_sub(1);
        } else if sequence < tail {
            break;
        }
    }
    ensure!(
        tail >= info.state.first_sequence,
        "Invalid observer retained tail"
    );
    Ok(tail)
}

/// Records the stream holds at or below `upper_sequence`: the sequences from
/// its first through `upper_sequence`, less the deleted ones among them.
/// [`retained_tail`] has already checked that the deletion list is complete.
fn retained_entries(info: &Info, upper_sequence: u64) -> u64 {
    let first = info.state.first_sequence;
    if info.state.messages == 0 || upper_sequence < first {
        return 0;
    }
    let deleted = info.state.deleted.as_deref().unwrap_or_default();
    let holes = deleted
        .iter()
        .filter(|sequence| (first..=upper_sequence).contains(*sequence))
        .count() as u64;
    (upper_sequence - first + 1).saturating_sub(holes)
}
