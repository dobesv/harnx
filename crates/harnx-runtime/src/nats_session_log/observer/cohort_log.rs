//! Cohort layout: the session's prefix in a shared stream, bounded by entry
//! numbers and pinned to the location and incarnation its record names.

use super::{DurableObserver, ObservedLog, ObserverBounds, ObserverCut, ObserverIdentityLost};
use crate::nats_session_log::cohort::{self, CohortEntry};
use crate::nats_session_log::window::{cohort_window_admitting, ScanRange};
use crate::nats_session_log::LogWindow;
use crate::session_log_layout::CohortLocation;
use anyhow::{ensure, Result};
use harnx_core::session::SessionLogEntry;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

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
    /// Entries are numbered without gaps and never removed one at a time, so
    /// a walk that stops short of H or finds a number missing met a prefix
    /// purged or started again; as for a missing entry, a changed record is
    /// reported first. The general reader hands a missing number back as a
    /// lost entry, but a cut promised every entry through H.
    pub(super) async fn read_cohort_window(
        &self,
        location: &CohortLocation,
        after_sequence: u64,
    ) -> Result<LogWindow> {
        let range = ScanRange {
            start: after_sequence.saturating_add(1),
            end: self.bounds.upper_sequence,
        };
        let end = range.end;
        // The walk visits entries one at a time; atomics only make the
        // closure Sync for the Send future.
        let taken = AtomicU64::new(range.start - 1);
        let gapped = AtomicBool::new(false);
        let window =
            cohort_window_admitting(&self.observer.log.jetstream, location, range, |entry| {
                // The gap comes first: an entry after a missing number may be
                // another incarnation's, and the gap's report rechecks the
                // record, which a foreign entry's refusal doesn't.
                if entry.number != taken.load(Ordering::Relaxed) + 1 {
                    gapped.store(true, Ordering::Relaxed);
                    anyhow::bail!("cohort entry {} follows a missing number", entry.number);
                }
                check_incarnation(self.observer.log.storage_key(), location, entry)?;
                taken.store(entry.number, Ordering::Relaxed);
                Ok(())
            })
            .await;
        match window {
            Ok(Some(window)) if window.capped || taken.into_inner() >= end => Ok(window),
            Err(error) if !gapped.into_inner() => Err(error),
            _ => Err(self.lost_entries().await),
        }
    }

    /// Entries this cut promised are gone under the pinned prefix. A changed
    /// or deleted record says more about why, so it is reported first.
    async fn lost_entries(&self) -> anyhow::Error {
        match self.observer.validate().await {
            Ok(()) => ObserverIdentityLost::StreamChanged.into(),
            Err(error) => error,
        }
    }

    pub(super) async fn read_cohort_entry(
        &self,
        location: &CohortLocation,
        number: u64,
    ) -> Result<SessionLogEntry> {
        let Some(entry) = cohort::entry(&self.observer.log.jetstream, location, number).await?
        else {
            // A referenced entry under an unchanged record means the prefix
            // was purged or started again.
            return Err(self.lost_entries().await);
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
