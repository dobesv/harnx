//! One committed treatment shared by service demand and session execution.

use super::daemon::{install_loaded_session_agent, load_session_agent};
use crate::config::{ConfigLock, GlobalConfig, ToolServerConfig};
use crate::nats_session_metadata::{
    experiment_state, ExperimentArm, ExperimentState, SessionMetadata, SessionMetadataStore,
};
use anyhow::{Context, Result};
use std::sync::Arc;

pub(super) struct PreparedActivationAgent {
    pub metadata: SessionMetadata,
    pub per_session: GlobalConfig,
    pub agent_setup: Result<()>,
}

impl PreparedActivationAgent {
    pub fn tool_servers(&self) -> Vec<ToolServerConfig> {
        if self.agent_setup.is_err() {
            return Vec::new();
        }
        super::daemon_background::configured_worker_services(&self.per_session)
    }
}

pub(super) fn enrollment_candidate(agent: &crate::config::Agent, variant: bool) -> ExperimentState {
    match agent.experiment() {
        Some(definition) => ExperimentState::Assigned {
            label: definition.label.clone(),
            arm: if variant {
                ExperimentArm::Variant
            } else {
                ExperimentArm::Baseline
            },
        },
        None => ExperimentState::None,
    }
}

// qual:allow(iosp) — load, settle and compose are ordered to separate store failures from durable setup errors
pub(super) async fn prepare_activation_agent(
    config: &GlobalConfig,
    store: &SessionMetadataStore,
    session_id: &str,
    lease: &crate::nats_lease::NatsSessionLease,
) -> Result<PreparedActivationAgent> {
    let mut metadata = store
        .get(session_id)
        .await?
        .with_context(|| {
            format!("refusing activation without canonical session metadata: {session_id}")
        })?
        .metadata;
    let per_session = Arc::new(ConfigLock::new(config.read().clone()));
    // Load failures are durable setup errors, not proof that no declaration exists.
    let baseline = load_session_agent(&per_session, &metadata);
    if let Ok(agent) = &baseline {
        if experiment_state(&metadata)? == Some(ExperimentState::Pending) {
            let candidate = enrollment_candidate(agent, rand::random());
            metadata = store
                .settle_pending_experiment(session_id, lease, candidate)
                .await?
                .metadata;
        }
    }
    let agent_setup = baseline
        .and_then(|agent| install_loaded_session_agent(&per_session, &metadata, agent))
        .and_then(|()| {
            super::daemon_session_exec::ensure_named_agent_has_model(&per_session, &metadata)
        });
    Ok(PreparedActivationAgent {
        metadata,
        per_session,
        agent_setup,
    })
}
