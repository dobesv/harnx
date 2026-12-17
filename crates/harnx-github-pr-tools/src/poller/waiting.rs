// SPDX-License-Identifier: MIT OR Apache-2.0

//! Polls of branch watches still waiting for their pull request.
//!
//! Each poll lists the open pull requests from the branch. None: poll again at the
//! active interval (a waiting watch never goes idle). One: read it, diff it against
//! empty cursors so everything already on it is reported, and bind the watch with the
//! opening batch staged in the same write; the usual delivery and commit follow, and
//! a crash in between replays the batch under the same admission id. Several: tell
//! the session and end the watch. A failed lookup or read keeps the watch waiting.

use super::{classify, PollOutcome, Poller};
use crate::{
    pr_ref::PrRef,
    watch::{
        diff, head_filter, render, several_open, Batch, Cursors, OpenPull, Tick, WatchingSession,
    },
};
use anyhow::{Context, Result};
use harnx_blob_store::pr_watches::{
    Binding, BranchTarget, PendingBatch, PrWatch, StoredPrWatch, WriteError,
};

impl Poller {
    /// Look for the pull request `stored` waits for, and act on what was found.
    pub(super) async fn poll_waiting(
        &self,
        tick: &Tick,
        stored: StoredPrWatch,
    ) -> Result<PollOutcome> {
        let watch = &stored.watch;
        let target = watch.branch.clone().with_context(|| {
            format!(
                "PR watch {} has neither a pull request nor a branch",
                watch.key()
            )
        })?;
        let looked_up = self
            .deps
            .fetcher
            .open_pulls(tick, &watch.owner, &watch.repo, &target)
            .await;
        let pulls = match classify(
            "open pull requests of the branch",
            looked_up,
            self.deps.clock.now(),
            self.deps.settings.active,
        ) {
            Ok(pulls) => pulls,
            Err(failure) => return self.record_failure(stored, failure).await,
        };
        match pulls.as_slice() {
            [] => self.keep_waiting(&stored).await,
            [pull] => self.open(tick, stored, &target, pull).await,
            several => self.stop_on_several(stored, &target, several).await,
        }
    }

    /// No pull request yet: look again after the active interval.
    async fn keep_waiting(&self, stored: &StoredPrWatch) -> Result<PollOutcome> {
        let mut watch = stored.watch.clone();
        watch.next_poll_at = self.deps.clock.now() + self.deps.settings.active;
        watch.last_error = None;
        Ok(match self.update(&watch, stored.revision).await? {
            Some(_) => PollOutcome::Unchanged,
            None => PollOutcome::Conflict,
        })
    }

    /// Bind to `pull` and deliver everything on it so far, unless the session already
    /// watches it through another live watch.
    async fn open(
        &self,
        tick: &Tick,
        stored: StoredPrWatch,
        target: &BranchTarget,
        pull: &OpenPull,
    ) -> Result<PollOutcome> {
        let watch = &stored.watch;
        let pr = PrRef::new(&watch.owner, &watch.repo, pull.number)?;
        if self.watched_elsewhere(watch, &pr).await? {
            return self.delete(&stored, PollOutcome::Superseded).await;
        }
        let outcome = self.deps.fetcher.fetch(tick, &pr).await;
        let snapshot = match classify(
            "pull request",
            outcome,
            self.deps.clock.now(),
            self.deps.settings.active,
        ) {
            Ok(snapshot) => snapshot,
            Err(failure) => return self.record_failure(stored, failure).await,
        };
        let now = self.deps.clock.now();
        let author = self.deps.fetcher.self_author();
        let found = diff(
            &snapshot,
            &Cursors::default(),
            WatchingSession {
                session_id: &watch.session_id,
                storage_key: &watch.storage_key,
                author: author.as_ref(),
            },
        );
        let pr_url = snapshot.pull.html_url.clone();
        let text = render(Batch {
            label: &pr.label(),
            pr_url: &pr_url,
            events: &found.events,
            incomplete: found.incomplete,
            opened: Some(&head_filter(target)),
        });
        let pending = PendingBatch {
            batch_seq: watch.batch_seq,
            text,
            cursors_after: serde_json::to_value(&found.cursors)?,
            terminal: found.terminal,
            last_activity_at_after: now,
            next_poll_at_after: self.next_poll(now, now),
        };
        let binding = Binding {
            number: pr.number,
            pr_url,
            cursors: serde_json::to_value(Cursors::default())?,
            pending: pending.clone(),
        };
        let bound = self
            .deps
            .watches
            .bind_checked(watch, stored.revision, binding)
            .await;
        match bound {
            Ok(staged) => self.deliver_staged(staged, &pending).await,
            Err(WriteError::Conflict) => Ok(PollOutcome::Conflict),
            Err(WriteError::Unavailable(error)) => Err(error),
        }
    }

    /// Whether another of the session's live watches (same incarnation, not expired)
    /// already follows `pr`.
    async fn watched_elsewhere(&self, waiting: &PrWatch, pr: &PrRef) -> Result<bool> {
        let now = self.deps.clock.now();
        let key = waiting.key();
        let watches = self
            .deps
            .watches
            .list_for_session(&waiting.storage_key)
            .await?;
        Ok(watches.iter().map(|s| &s.watch).any(|other| {
            other.key() != key
                && other.session_created_at == waiting.session_created_at
                && other.expires_at > now
                && other.number == Some(pr.number)
                && other.owner.eq_ignore_ascii_case(&pr.owner)
                && other.repo.eq_ignore_ascii_case(&pr.repo)
        }))
    }

    /// Several open pull requests from the branch: say so and end the watch.
    async fn stop_on_several(
        &self,
        stored: StoredPrWatch,
        target: &BranchTarget,
        pulls: &[OpenPull],
    ) -> Result<PollOutcome> {
        let watch = &stored.watch;
        let now = self.deps.clock.now();
        let urls: Vec<&str> = pulls.iter().map(|p| p.html_url.as_str()).collect();
        let repo = format!("{}/{}", watch.owner, watch.repo);
        let pending = PendingBatch {
            batch_seq: watch.batch_seq,
            text: several_open(&repo, &head_filter(target), &urls),
            cursors_after: watch.cursors.clone(),
            terminal: true,
            last_activity_at_after: now,
            next_poll_at_after: now + self.deps.settings.active,
        };
        self.stage_and_deliver(stored, pending).await
    }
}
