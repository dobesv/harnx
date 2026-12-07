//! Internal experiment state is owned only at the protected property key.

use super::{
    ExperimentState, SessionMetadata, SessionProperties, SessionProperty, EXPERIMENT_PROPERTY,
    SESSION_PROPERTIES_NAMESPACE,
};
use anyhow::{Context, Result};

/// Missing means legacy, not pending. Never inspect user-owned `experiment`
/// properties or `dev.harnx.experiment` extensions for enrollment authority.
pub fn experiment_state(metadata: &SessionMetadata) -> Result<Option<ExperimentState>> {
    let Some(value) = metadata
        .extensions
        .get(SESSION_PROPERTIES_NAMESPACE)
        .and_then(|properties| properties.get(EXPERIMENT_PROPERTY))
    else {
        return Ok(None);
    };
    // Validate only the owned key. Older records may contain unrelated opaque
    // property values that metadata validation has always accepted.
    let property: SessionProperty =
        serde_json::from_value(value.clone()).context("decode internal _experiment property")?;
    let state: ExperimentState = serde_json::from_value(property.value.clone())
        .context("decode internal _experiment state")?;
    state.validate()?;
    anyhow::ensure!(
        property.inherit == matches!(state, ExperimentState::Assigned { .. }),
        "internal _experiment inherit must be true only for assigned state"
    );
    Ok(Some(state))
}

pub(super) fn put_experiment_state(
    properties: &mut SessionProperties,
    state: &ExperimentState,
) -> Result<()> {
    state.validate()?;
    properties.put(
        EXPERIMENT_PROPERTY,
        serde_json::to_value(state)?,
        Some(matches!(state, ExperimentState::Assigned { .. })),
    );
    Ok(())
}

impl super::SessionMetadataStore {
    /// Commit a first-activation candidate only while eligibility is pending.
    /// The caller samples once, outside CAS retries, and uses the returned winner.
    /// Live lease ownership is revalidated before every publish, including a
    /// transport resend at an unchanged revision, retaining the metadata fence
    /// and revision CAS. Lease loss after that check is not atomically excluded.
    pub async fn settle_pending_experiment(
        &self,
        session_id: &str,
        lease: &crate::nats_lease::NatsSessionLease,
        candidate: ExperimentState,
    ) -> Result<super::MetadataRecord> {
        candidate.validate()?;
        anyhow::ensure!(
            !matches!(candidate, ExperimentState::Pending),
            "experiment enrollment candidate must be terminal"
        );
        self.patch_guarded_if_changed_checked(
            session_id,
            super::store::PatchGuard::for_worker(lease.fence_token()),
            |metadata| {
                if experiment_state(metadata)? != Some(ExperimentState::Pending) {
                    return Ok(false);
                }
                // Decode only our key; unrelated legacy properties may be opaque.
                let properties = metadata
                    .extensions
                    .get_mut(SESSION_PROPERTIES_NAMESPACE)
                    .and_then(serde_json::Value::as_object_mut)
                    .context("pending experiment has no properties object")?;
                properties.insert(
                    EXPERIMENT_PROPERTY.to_owned(),
                    serde_json::json!({
                        "value": candidate,
                        "inherit": matches!(candidate, ExperimentState::Assigned { .. }),
                    }),
                );
                Ok(true)
            },
            || async {
                anyhow::ensure!(
                    lease.revalidate_ownership().await?,
                    "refusing experiment enrollment without live session lease ownership"
                );
                Ok(())
            },
        )
        .await
    }
}

#[cfg(test)]
#[path = "experiment_tests.rs"]
mod tests;
