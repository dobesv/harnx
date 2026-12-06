//! Shared declaration, durable assignment and per-activation experiment context.

use serde::{Deserialize, Deserializer, Serialize};

/// One named baseline/variant trial. Baseline uses ordinary agent settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentExperiment {
    #[serde(deserialize_with = "nonblank_label")]
    pub label: String,
    #[serde(deserialize_with = "experiment_patches")]
    pub patches: Vec<String>,
}

fn nonblank_label<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    let label = value
        .as_str()
        .ok_or_else(|| serde::de::Error::custom("experiment label must be a string"))?
        .to_owned();
    if label.trim().is_empty() {
        return Err(serde::de::Error::custom(
            "experiment label must not be blank",
        ));
    }
    Ok(label)
}

fn experiment_patches<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
    let patches = super::deserialize_patches(deserializer)?;
    crate::jaq::validate_filters_with_globals(&patches, super::PATCH_GLOBAL_NAMES)
        .map_err(serde::de::Error::custom)?;
    Ok(patches)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExperimentArm {
    Baseline,
    Variant,
}

/// Absence of this state in metadata means legacy, never eligible for enrollment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ExperimentState {
    Pending,
    None,
    Assigned { label: String, arm: ExperimentArm },
}

impl<'de> Deserialize<'de> for ExperimentState {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // Empty struct variants enforce unknown-field rejection too. Serde's
        // unit variants otherwise ignore extra fields in internally tagged JSON.
        #[derive(Deserialize)]
        #[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
        enum StoredState {
            Pending {},
            None {},
            Assigned {
                #[serde(deserialize_with = "nonblank_label")]
                label: String,
                arm: ExperimentArm,
            },
        }
        Ok(match StoredState::deserialize(deserializer)? {
            StoredState::Pending {} => Self::Pending,
            StoredState::None {} => Self::None,
            StoredState::Assigned { label, arm } => Self::Assigned { label, arm },
        })
    }
}

impl ExperimentState {
    /// Validate trusted Rust construction as well as deserialized records.
    pub fn validate(&self) -> anyhow::Result<()> {
        if let Self::Assigned { label, .. } = self {
            anyhow::ensure!(
                !label.trim().is_empty(),
                "experiment label must not be blank"
            );
        }
        Ok(())
    }
}

/// Runtime-only context: assignment is distinct from currently applied treatment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExperimentTelemetry {
    pub label: String,
    pub arm: ExperimentArm,
    pub applied: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn experiment_deserializers_validate_labels_and_patch_globals() {
        assert_eq!(nonblank_label(json!("trial")).unwrap(), "trial");
        assert!(nonblank_label(json!(12)).is_err());
        assert!(nonblank_label(json!("  ")).is_err());
        assert_eq!(
            experiment_patches(json!(".instructions = $user.user_id")).unwrap(),
            [".instructions = $user.user_id"]
        );
        assert!(experiment_patches(json!("$unbound")).is_err());
    }
}
