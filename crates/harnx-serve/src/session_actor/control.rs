//! Local decisions share the actor's authorized observer generation.

use super::{
    open_actor_nats_session, prompt_config_for_agent_session_from_global, SessionActor,
    SessionActorConfig, SessionKey,
};
use crate::local_observer::LocalObserver;
use std::sync::Arc;

pub(super) struct ControlContext {
    pub config: SessionActorConfig,
    pub key: SessionKey,
    pub observer: Option<Arc<LocalObserver>>,
}

impl SessionActor {
    // qual:allow(dry, boilerplate) reason: "Clones key, configuration and immutable observer handles only; no transcript payload."
    pub(super) fn control_context(&self) -> ControlContext {
        ControlContext {
            config: self.actor_config.clone(),
            key: self.key.clone(),
            observer: self.observer.clone(),
        }
    }
}

impl ControlContext {
    // qual:allow(iosp) — Open controls under the authorized observer cut before returning a frontend session.
    pub async fn open(&self) -> anyhow::Result<harnx_runtime::NatsSession> {
        let config = prompt_config_for_agent_session_from_global(
            &self.config.base_config,
            &self.key,
            self.config.call_fn.is_some(),
        )
        .await;
        if let Some(read) = &self.observer {
            read.replay.cut().validate().await?;
        }
        open_actor_nats_session(
            &config,
            &self.config.local_worker,
            self.key.clone(),
            harnx_core::abort::create_abort_signal(),
        )
        .await?
        .with_observer_reads_pinned(self.observer.as_ref().map(|read| read.replay.cut()))
        .await
    }
}
