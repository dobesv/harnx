//! Cohort layout: the session's prefix in a shared stream, bounded by entry
//! numbers and pinned to the location and incarnation its record names.

use super::{DurableObserver, ObservedLog, ObserverBounds, ObserverCut, ObserverIdentityLost};
use crate::nats_session_log::cohort::{self, CohortEntry};
use crate::nats_session_log::LogWindow;
use crate::session_log_layout::CohortLocation;
use anyhow::{ensure, Result};
use harnx_core::session::SessionLogEntry;

impl DurableObserver {
    /// Entries are numbered from 1 without gaps and are never removed one at
    /// a time, so the retained tail of a cohort cut is its upper bound.
    pub(super) async fn capture_cohort(
        &self,
        location: &CohortLocation,
        through_seq: u64,
    ) -> Result<(Option<ObservedLog>, ObserverBounds)> {
        let upper = match cohort::tail(&self.log.jetstream, location).await? {
            Some(tail) => {
                check_incarnation(self.log.storage_key(), location, &tail)?;
                tail.number.min(through_seq)
            }
            None => 0,
        };
        Ok((
            Some(ObservedLog::from(location.clone())),
            ObserverBounds {
                upper_sequence: upper,
                retained_tail: upper,
                retained_entries: upper,
            },
        ))
    }
}

impl ObserverCut {
    /// Entries this cut promised are gone from the pinned log: a cohort
    /// prefix, or a legacy stream. A changed or deleted record says more
    /// about why, so it is reported first. Only the record is reread: the
    /// loss is already seen, and a failure to read the log again would only
    /// hide it behind a transport error.
    pub(super) async fn lost_entries(&self) -> anyhow::Error {
        match self.observer.read_metadata().await {
            Err(error) if error.is::<ObserverIdentityLost>() => error,
            _ => ObserverIdentityLost::StreamChanged.into(),
        }
    }

    /// Entry `number` and the size of its stored payload.
    pub(super) async fn read_cohort_entry(
        &self,
        location: &CohortLocation,
        number: u64,
    ) -> Result<(usize, SessionLogEntry)> {
        let Some(entry) = cohort::entry(&self.observer.log.jetstream, location, number).await?
        else {
            // A referenced entry under an unchanged record means the prefix
            // was purged or started again.
            return Err(self.lost_entries().await);
        };
        check_incarnation(self.observer.log.storage_key(), location, &entry)?;
        let payload_bytes = entry.payload.len();
        Ok((payload_bytes, cohort::decode(location, entry)?.1))
    }

    /// Entries `after + 1` through `end`, each read by number: a window this
    /// short costs fewer requests than a consumer's lookup, creation, pull
    /// and deletion.
    pub(super) async fn cohort_window_by_number(
        &self,
        location: &CohortLocation,
        after: u64,
        end: u64,
    ) -> Result<LogWindow> {
        let mut window = LogWindow::default();
        for number in after + 1..=end {
            let (payload_bytes, entry) = self.read_cohort_entry(location, number).await?;
            if window.take_entry(number, payload_bytes, entry, end) {
                break;
            }
        }
        window.scanned_through = Some(window.entries.last().map_or(after, |(number, _)| *number));
        Ok(window)
    }
}

/// An entry that carries another incarnation's message id is never this
/// observer's session's. Each incarnation has its own prefix, so no append
/// through a location stores one; this guards against anything else that
/// writes under the pinned prefix.
pub(super) fn check_incarnation(
    storage_key: &str,
    location: &CohortLocation,
    entry: &CohortEntry,
) -> Result<()> {
    ensure!(
        !cohort::of_another_incarnation(
            &location.message_id(storage_key, ""),
            entry.message_id.as_deref(),
        ),
        ObserverIdentityLost::StreamChanged
    );
    Ok(())
}
