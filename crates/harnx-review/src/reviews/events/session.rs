// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{open_watches, EventSession};
use crate::{
    error::Result,
    reviews::{
        gone,
        model::{ReviewVersion, ViewedVersion},
    },
};
use axum::response::sse::Event;
use chrono::Utc;
use tokio::{
    sync::{mpsc, watch},
    time::{Instant, MissedTickBehavior},
};

impl EventSession {
    pub(super) async fn serve(mut self, mut shutdown: watch::Receiver<bool>) {
        let mut reconcile = tokio::time::interval_at(
            Instant::now() + self.api.store.policy.reconcile_interval,
            self.api.store.policy.reconcile_interval,
        );
        reconcile.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            if *shutdown.borrow() {
                return;
            }
            let until_expiry = (self.grant.expires_at - Utc::now())
                .to_std()
                .unwrap_or_default();
            if until_expiry.is_zero() {
                return;
            }
            // Reserve half the <=30s budget for a possibly slow shared-session/GitHub recheck.
            let due = (self.authorized_at + self.api.store.policy.auth_interval / 2)
                .min(Instant::now() + until_expiry);
            let sender = self.sender.clone();
            let result = tokio::select! {
                biased;
                _ = sender.closed() => return,
                _ = shutdown.changed() => return,
                result = tokio::time::timeout_at(due, self.forward(&mut reconcile)) => result,
            };
            if result.is_ok() {
                // EOF is authoritative: clients must fully reread on every reconnect/error,
                // even when a full notification queue cannot carry a final error notice.
                return;
            }
            let interval_left = (self.authorized_at + self.api.store.policy.auth_interval)
                .saturating_duration_since(Instant::now());
            let budget = (self.grant.expires_at - Utc::now())
                .to_std()
                .unwrap_or_default()
                .min(interval_left);
            if budget.is_zero() {
                return;
            }
            let grant = tokio::select! {
                biased;
                _ = sender.closed() => return,
                _ = shutdown.changed() => return,
                result = tokio::time::timeout(budget, self.recheck()) => match result {
                    Ok(Ok(grant)) => grant,
                    _ => return,
                },
            };
            if grant.actor.github_user_id != self.grant.actor.github_user_id {
                return;
            }
            self.grant = grant;
            self.authorized_at = Instant::now();
        }
    }
    /// The stream outlives its request, so the browser is verified again from the saved
    /// cookie before access is rechecked.
    async fn recheck(&self) -> Result<crate::auth::BrowserGrant> {
        let browser = self.api.access.reverify(&self.headers).await?;
        crate::reviews::api::browser_gate(&self.api, &browser, &self.route).await
    }
    async fn forward(&mut self, reconcile: &mut tokio::time::Interval) -> Result<()> {
        loop {
            if self.reconcile_due {
                // Reopen before authoritative reads, covering reconnect, lost notifications and silent stalls.
                let (review, viewed) = self.recover().await?;
                self.reconcile_due = false;
                self.emit_event(super::revision_event("reconcile", &review, &viewed)?);
            }
            let sender = self.sender.clone();
            tokio::select! {
                biased;
                permit = sender.reserve(), if self.overflow => {
                    permit.map_err(|_| gone())?.send(invalidation("overflow"));
                    self.overflow = false;
                }
                changed = self.review_watch.changed() => {
                    if changed.is_err() { self.recover().await?; self.emit("resync"); }
                    else { self.emit("review"); }
                }
                changed = self.viewed_watch.changed() => {
                    if changed.is_err() { self.recover().await?; self.emit("resync"); }
                    else { self.emit("viewed"); }
                }
                // The auth deadline can cancel this future at any await. The flag keeps the
                // reconciliation due, so it runs after the recheck instead of a full interval later.
                _ = reconcile.tick() => self.reconcile_due = true,
            }
        }
    }
    async fn recover(&mut self) -> Result<(ReviewVersion, ViewedVersion)> {
        let (review, viewed) = open_watches(
            &self.api.store,
            &self.route,
            self.grant.actor.github_user_id,
            self.permit.clone(),
        )
        .await?;
        let (review_version, viewed_version) = self
            .api
            .store
            .read_viewed_with_review(
                &self.route.target,
                self.route.generation()?,
                self.grant.actor.github_user_id,
            )
            .await?;
        self.review_watch = review;
        self.viewed_watch = viewed;
        Ok((review_version, viewed_version))
    }
    fn emit(&mut self, reason: &'static str) {
        self.emit_event(invalidation(reason));
    }
    fn emit_event(&mut self, event: Event) {
        if matches!(
            self.sender.try_send(event),
            Err(mpsc::error::TrySendError::Full(_))
        ) {
            self.overflow = true;
        }
    }
}
fn invalidation(reason: &'static str) -> Event {
    Event::default()
        .event("invalidate")
        .data(format!("{{\"reason\":\"{reason}\"}}"))
}
