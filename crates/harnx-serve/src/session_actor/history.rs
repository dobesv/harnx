use super::*;
use harnx_runtime::nats_session_log::ObserverIdentityLost;

impl SessionActor {
    pub(super) async fn subscription(&self) -> SubscribeResult {
        let mut result = SubscribeResult {
            observer_error: None,
            observer: self.observer.clone(),
            snapshot: HistorySnapshot::default(),
            history_warnings: self.history_warnings.clone(),
            state: self.state.clone(),
            events: self.broadcast_tx.subscribe(),
            log_entries: None,
            tokens_usage: None,
            session_base: None,
        };
        if self.actor_config.call_fn.is_some() {
            result.snapshot = self.injected_history_snapshot().await;
        }
        result
    }

    pub(super) async fn reply_to_subscription(
        &mut self,
        reply: tokio::sync::oneshot::Sender<SubscribeResult>,
        events: crate::local_events::LocalEventReceiver,
        reap_sleep: &mut std::pin::Pin<&mut Sleep>,
        refreshed: Refreshed,
    ) {
        match self.identity_lost {
            true => self.answer_retired_subscription(reply).await,
            false => {
                self.answer_current_subscription(reply, events, reap_sleep, refreshed)
                    .await
            }
        }
    }

    async fn answer_retired_subscription(
        &self,
        reply: tokio::sync::oneshot::Sender<SubscribeResult>,
    ) {
        let mut subscription = self.subscription().await;
        subscription.observer_error = Some("Session identity lost; attach again".into());
        let _ = reply.send(subscription);
    }

    async fn answer_current_subscription(
        &mut self,
        reply: tokio::sync::oneshot::Sender<SubscribeResult>,
        events: crate::local_events::LocalEventReceiver,
        reap_sleep: &mut std::pin::Pin<&mut Sleep>,
        refreshed: Refreshed,
    ) {
        self.republish_pending_activation(refreshed.current).await;
        let observer_error = Box::pin(self.follow_external_work(reap_sleep))
            .await
            .err()
            .map(|error| format!("Failed to follow session: {error:#}"));
        let mut subscription = self.subscription().await;
        subscription.observer_error = observer_error;
        subscription.events = events;
        let _ = reply.send(subscription);
    }

    pub(super) async fn answer_observe(
        &mut self,
        reply: tokio::sync::oneshot::Sender<SubscribeResult>,
    ) {
        self.refresh_history_snapshot().await;
        let _ = reply.send(self.subscription().await);
    }

    pub(super) fn publish_attachment_metadata(&self) {
        if let Some(observer) = &self.observer {
            self.broadcast_tx
                .output(LocalEvent::Attachments(observer.clone()))
        }
    }

    pub(super) async fn injected_history_snapshot(&self) -> HistorySnapshot {
        if self.actor_config.call_fn.is_none() {
            return HistorySnapshot::default();
        }
        let config = prompt_config_for_agent_session_from_global(
            &self.actor_config.base_config,
            &self.key,
            true,
        )
        .await;
        let snapshot = config
            .read()
            .session
            .as_ref()
            .map(|session| HistorySnapshot::from_messages(&session.messages))
            .unwrap_or_default();
        snapshot
    }

    pub(super) async fn refresh_history_snapshot(&mut self) {
        self.refresh_for_request(None).await;
    }

    /// Check before materializing a Get or republishing an activation on
    /// Subscribe. Dropping a guarded reply here gives the route a retryable
    /// failure without acquiring a subscription.
    pub(super) async fn refresh_for_request(&mut self, authorized: Option<DateTime<Utc>>) -> bool {
        self.refresh(authorized).await.answer
    }

    pub(super) async fn refresh(&mut self, authorized: Option<DateTime<Utc>>) -> Refreshed {
        let stale = Refreshed {
            answer: authorized.is_none(),
            current: false,
        };
        if self.identity_lost {
            return stale;
        }
        match self.load_history_snapshot(authorized).await {
            Ok(loaded) => self.apply_loaded_history(loaded),
            Err(error) => {
                // A request mismatch must not replace a warm actor's warnings.
                if authorized.is_none() || error.is::<ObserverIdentityLost>() {
                    self.handle_history_refresh_error(error);
                } else {
                    // The dropped reply tells the client only that its
                    // incarnation is unconfirmed, so record the cause here.
                    log::warn!(
                        "session {}/{}: cannot confirm the authorized incarnation: {error:#}",
                        self.key.agent(),
                        self.key.session
                    );
                }
                return stale;
            }
        }
        Refreshed {
            answer: crate::session_access::AuthorizedIncarnation::admits(
                authorized,
                self.attached_incarnation(),
            ),
            current: true,
        }
    }

    fn apply_loaded_history(&mut self, loaded: LoadedHistorySnapshot) {
        if self.active_run.is_none() && !matches!(self.state, SessionState::Interrupting) {
            self.state = loaded.state.unwrap_or(SessionState::Idle);
        }
        self.worker_active = loaded
            .observer
            .as_ref()
            .is_some_and(|read| read.worker_active);
        self.observer = loaded.observer;
        self.history_warnings = loaded.warnings;
    }

    // qual:allow(coupling, deh) reason: "Classify typed anyhow errors at the observer boundary: missing never-attached metadata is recoverable; other identity loss retires the actor."
    fn handle_history_refresh_error(&mut self, error: anyhow::Error) {
        match (
            self.observer.is_none(),
            error.downcast_ref::<ObserverIdentityLost>(),
        ) {
            (true, Some(ObserverIdentityLost::SessionMissing)) => self.reset_unattached_history(),
            (_, Some(_)) => self.retire_identity(),
            (_, None) => self.warn_history_read_error(error),
        }
    }

    fn reset_unattached_history(&mut self) {
        // A never-attached actor has no old generation to retire.
        if self.active_run.is_none() {
            self.state = SessionState::Idle;
        }
        self.history_warnings.clear();
        self.worker_active = false;
    }

    fn warn_history_read_error(&mut self, error: anyhow::Error) {
        // An outage or failed presentation doesn't prove identity loss.
        self.history_warnings = vec![format!("Failed to load session history: {error:#}")];
    }

    fn retire_identity(&mut self) {
        self.identity_lost = true;
        self.observer = None;
        self.worker_active = false;
        self.history_warnings.clear();
        self.pending.clear();
        self.state = SessionState::Idle;
        // Close admission immediately, including handles already handed out.
        // An active execution task still settles normally; don't abort it.
        self.rx.close();
        while self.rx.try_recv().is_ok() {}
        self.deregister();
    }

    pub(super) async fn answer_get(
        &mut self,
        reply: tokio::sync::oneshot::Sender<SessionInfo>,
        authorized: Option<DateTime<Utc>>,
    ) {
        if !self.refresh_for_request(authorized).await {
            return;
        }
        if self.identity_lost {
            let _ = reply.send(self.session_info().await);
            return;
        }
        let info = self.session_info().await;
        // Materialization is fallible and can outlive the refresh's identity
        // check. Never pair an invalidated transcript with cached pending state.
        let info = match (self.validate_attached_identity().await, self.identity_lost) {
            (_, true) => self.session_info().await,
            (Ok(()), false) => info,
            (Err(error), false) => return fail_get_closed(&self.key, &error),
        };
        let _ = reply.send(info);
    }

    /// `created_at` of the metadata incarnation this actor is attached to.
    pub(super) fn attached_incarnation(&self) -> Option<chrono::DateTime<chrono::Utc>> {
        self.observer.as_deref().map(LocalObserver::incarnation)
    }

    /// A cold control must attach before it can use the actor's pinned
    /// admission and control paths. A warm actor can validate its existing
    /// cut without replaying history. Identity loss closes this mailbox.
    pub(super) async fn bind_incarnation(
        &mut self,
        authorized: DateTime<Utc>,
    ) -> Option<DateTime<Utc>> {
        if self.observer.is_none() {
            self.refresh_for_request(Some(authorized)).await;
        } else {
            self.validate_attached_identity().await.ok()?;
        }
        self.attached_incarnation()
    }

    /// Admission can lose the pin after its initial check. Close the
    /// mailbox before replying so the routes report a retryable failure.
    /// Some admission steps return untyped errors, so recheck the cut
    /// instead of inferring identity loss from an error message.
    pub(super) async fn reject_admission(&mut self, error: anyhow::Error) -> PromptResult {
        if error.is::<ObserverIdentityLost>() {
            self.retire_identity();
        } else if let Err(check) = self.validate_attached_identity().await {
            log::warn!("could not confirm session identity after prompt rejection: {check:#}");
        }
        PromptResult::Rejected {
            reason: format!("{error:#}"),
        }
    }

    /// Check the attached observer still names the current incarnation,
    /// retiring this actor when the check confirms it doesn't. Every error
    /// passes through; only a typed identity loss retires.
    pub(super) async fn validate_attached_identity(&mut self) -> anyhow::Result<()> {
        let Some(previous) = &self.observer else {
            return Ok(());
        };
        let result = previous.replay.cut().validate().await;
        if result
            .as_ref()
            .is_err_and(|error| error.is::<ObserverIdentityLost>())
        {
            self.retire_identity();
        }
        result
    }

    async fn load_history_snapshot(
        &self,
        authorized: Option<DateTime<Utc>>,
    ) -> anyhow::Result<LoadedHistorySnapshot> {
        match self.actor_config.call_fn.is_some() {
            true => Ok(LoadedHistorySnapshot::default()),
            false => self.load_observed_history(authorized).await,
        }
    }

    async fn load_observed_history(
        &self,
        authorized: Option<DateTime<Utc>>,
    ) -> anyhow::Result<LoadedHistorySnapshot> {
        self.validate_cached_history().await?;
        let observer = Arc::new(Box::pin(self.read_observer(authorized)).await?);
        self.validate_cached_history().await?;
        crate::ag_ui_local::same_incarnation(self.observer.as_deref(), &observer)?;
        let state = observer.state(self.lease_acquisition_timeout()).await?;
        observer.check_failed_projection().await?;
        let warnings = observer.warnings(self.key.session());
        Ok(LoadedHistorySnapshot {
            observer: Some(observer),
            state: Some(state),
            warnings,
        })
    }

    /// A warm actor reads only what was appended since its cached cut,
    /// falling back to the whole log when its plan can't be advanced. A cut
    /// of another incarnation fails the refresh as identity loss, as
    /// `load_observed_history`'s checks would after a full read.
    async fn read_observer(
        &self,
        authorized: Option<DateTime<Utc>>,
    ) -> anyhow::Result<LocalObserver> {
        let config = &self.actor_config.base_config;
        match &self.observer {
            Some(previous) => LocalObserver::advance(previous, config, &self.key, authorized).await,
            None => LocalObserver::load_authorized(config, &self.key, None, authorized).await,
        }
    }

    async fn validate_cached_history(&self) -> anyhow::Result<()> {
        match &self.observer {
            Some(previous) => previous.replay.cut().validate().await,
            None => Ok(()),
        }
    }
}

/// What refreshing the actor's observer for one request found.
#[derive(Clone, Copy)]
pub(super) struct Refreshed {
    /// The request may be answered.
    pub answer: bool,
    /// The actor's observer was read for this request. When the read fails,
    /// an unguarded request is still answered from the cached observer.
    pub current: bool,
}

/// An inconclusive identity check leaves cached state that may belong to a
/// previous incarnation's owner. Dropping the reply fails the Get closed: the
/// route answers 503 rather than serve that state.
fn fail_get_closed(key: &SessionKey, error: &anyhow::Error) {
    log::warn!(
        "session/get for {}/{}: cannot confirm session identity: {error:#}",
        key.agent(),
        key.session
    );
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod incarnation_tests;

#[cfg(test)]
mod republish_tests;
