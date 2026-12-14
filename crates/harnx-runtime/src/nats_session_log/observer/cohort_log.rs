//! Cohort layout: the session's prefix in a shared stream, bounded by entry
//! numbers and pinned to the location and incarnation its record names.

use super::{DurableObserver, ObservedLog, ObserverBounds, ObserverCut, ObserverIdentityLost};
use crate::nats_session_log::cohort::{self, CohortEntry};
use crate::nats_session_log::window::{cohort_window_admitting, ScanRange};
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
            },
        ))
    }
}

impl ObserverCut {
    /// A cohort page over entry numbers after `after_sequence` through H.
    /// A walk that stops short of H met a prefix purged or started again.
    pub(super) async fn read_cohort_window(
        &self,
        location: &CohortLocation,
        after_sequence: u64,
    ) -> Result<LogWindow> {
        let range = ScanRange {
            start: after_sequence.saturating_add(1),
            end: self.bounds.upper_sequence,
        };
        cohort_window_admitting(&self.observer.log.jetstream, location, range, |entry| {
            check_incarnation(self.observer.log.storage_key(), location, entry)
        })
        .await?
        .ok_or_else(|| ObserverIdentityLost::StreamChanged.into())
    }

    pub(super) async fn read_cohort_entry(
        &self,
        location: &CohortLocation,
        number: u64,
    ) -> Result<SessionLogEntry> {
        let Some(entry) = cohort::entry(&self.observer.log.jetstream, location, number).await?
        else {
            // A referenced entry under an unchanged record means the prefix
            // was purged or started again. Report a changed record first,
            // since it says more about why the entry is gone.
            self.observer.validate().await?;
            return Err(ObserverIdentityLost::StreamChanged.into());
        };
        check_incarnation(self.observer.log.storage_key(), location, &entry)?;
        Ok(cohort::decode(location, entry)?.1)
    }
}

/// An entry that carries another incarnation's message id is never this
/// observer's session's. Each incarnation has its own prefix, so no append
/// through a location stores one; this guards against anything else that
/// writes under the pinned prefix.
fn check_incarnation(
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
