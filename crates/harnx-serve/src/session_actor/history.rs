use super::*;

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
        let loaded = self.load_history_snapshot().await;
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

    // qual:allow(dry, boilerplate) reason: "Successful load and failed-refresh preservation construct different states; neither is a base for the other."
    async fn load_history_snapshot(&self) -> LoadedHistorySnapshot {
        if self.actor_config.call_fn.is_some() {
            return LoadedHistorySnapshot::default();
        }
        let result = async {
            if let Some(previous) = &self.observer {
                previous.replay.cut().validate().await?;
            }
            let observer = Arc::new(
                LocalObserver::load(&self.actor_config.base_config, &self.key, None).await?,
            );
            if let Some(previous) = &self.observer {
                previous.replay.cut().validate().await?;
            }
            crate::ag_ui_local::same_incarnation(self.observer.as_deref(), &observer)?;
            let state = observer.state(self.lease_acquisition_timeout()).await?;
            let warnings = observer.warnings(self.key.session());
            Ok::<_, anyhow::Error>(LoadedHistorySnapshot {
                observer: Some(observer),
                state: Some(state),
                warnings,
            })
        }
        .await;
        match result {
            Ok(loaded) => loaded,
            Err(error) if self.observer.is_none() && error.to_string().contains("Not Found") => {
                Default::default()
            }
            Err(error) => LoadedHistorySnapshot {
                observer: self.observer.clone(),
                state: Some(self.state.clone()),
                warnings: vec![format!("Failed to load session history: {error:#}")],
            },
        }
    }
}

#[cfg(test)]
mod tests;
