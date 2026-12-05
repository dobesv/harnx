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
        // Remote attachment is migrated in T5. Preserve its existing on-demand
        // compatibility input without ever storing that payload in this actor.
        if self.key.cluster() != harnx_runtime::config::LOCAL_CLUSTER_KEY {
            if let Ok(loaded) = crate::load_nats_session_state(
                &self.actor_config.base_config,
                self.key.target(),
                self.key.session(),
            )
            .await
            {
                result.snapshot = HistorySnapshot::from_entries(
                    &loaded.entries,
                    &loaded.base_session,
                    loaded.worker_active,
                )
                .unwrap_or_default();
                result.tokens_usage = Some(crate::ag_ui::UsageContextSnapshot::from_session(
                    &loaded.session,
                ));
                result.session_base = Some(loaded.base_session);
                result.log_entries = Some(loaded.entries);
            }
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
