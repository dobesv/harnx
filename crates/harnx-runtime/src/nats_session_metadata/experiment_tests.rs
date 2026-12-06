use super::*;
use crate::nats_session_metadata::{
    apply_to_initializer, session_properties, ChildSessionMetadataPatch, ExperimentArm,
    SessionInitializer, SessionPropertiesUpdate, CUSTOM_PROPERTIES_MAX, PROPERTY_DEFINITIONS,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

fn metadata(state: ExperimentState) -> SessionMetadata {
    SessionMetadata::new(
        "test",
        SessionInitializer::named("agent", Default::default())
            .with_experiment_state(state)
            .unwrap(),
    )
}

#[test]
fn experiment_owned_state_and_envelope_are_validated() {
    let mut record = metadata(ExperimentState::Pending);
    for (value, inherit) in [
        (json!({"state": "pending"}), true),
        (json!({"state": "none"}), true),
        (
            json!({"state": "assigned", "label": "trial", "arm": "baseline"}),
            false,
        ),
        (
            json!({"state": "assigned", "label": " ", "arm": "variant"}),
            true,
        ),
        (
            json!({"state": "assigned", "label": "trial", "arm": "other"}),
            true,
        ),
        (json!({"state": "none", "extra": 1}), false),
        (json!(null), false),
    ] {
        record.extensions.insert(
            SESSION_PROPERTIES_NAMESPACE.into(),
            json!({EXPERIMENT_PROPERTY: {"value": value, "inherit": inherit}}),
        );
        assert!(experiment_state(&record).is_err(), "{value}");
        assert!(record.validate("test").is_err(), "{value}");
    }
    record.extensions.insert(
        SESSION_PROPERTIES_NAMESPACE.into(),
        json!({EXPERIMENT_PROPERTY: "not an envelope"}),
    );
    assert!(record.validate("test").is_err());
    assert!(SessionInitializer::named("agent", Default::default())
        .with_experiment_state(ExperimentState::Assigned {
            label: " ".into(),
            arm: ExperimentArm::Baseline
        })
        .is_err());
}

#[test]
fn experiment_internal_key_rejects_public_and_child_writes() {
    assert!(!PROPERTY_DEFINITIONS
        .iter()
        .any(|definition| definition.name == EXPERIMENT_PROPERTY));
    let mut initializer = SessionInitializer::named("agent", Default::default())
        .with_experiment_state(ExperimentState::None)
        .unwrap();
    for update in [
        json!({"set": [{"name": "_experiment", "value": "forged"}]}),
        json!({"set": [{"name": "_experiment", "value": null}]}),
        json!({"set": [{"name": "_experiment", "inherit": true}]}),
        json!({"clear": ["_experiment"]}),
    ] {
        let mut properties = initializer.properties.clone();
        let parsed: SessionPropertiesUpdate = serde_json::from_value(update.clone()).unwrap();
        assert!(parsed
            .validate()
            .unwrap_err()
            .to_string()
            .contains("set by Harnx"));
        assert!(parsed.apply(&mut properties).is_err());
        assert_eq!(properties, initializer.properties);
        let patch: ChildSessionMetadataPatch =
            serde_json::from_value(json!({"properties": update})).unwrap();
        let before = initializer.clone();
        assert!(apply_to_initializer(&mut initializer, &patch).is_err());
        assert_eq!(initializer, before);
    }
}

#[test]
fn experiment_inheritance_and_quota_are_internal_only() {
    for state in [
        ExperimentState::Pending,
        ExperimentState::None,
        ExperimentState::Assigned {
            label: "trial".into(),
            arm: ExperimentArm::Variant,
        },
    ] {
        let record = metadata(state.clone());
        let mut properties = session_properties(&record).unwrap();
        assert_eq!(
            properties.get(EXPERIMENT_PROPERTY).unwrap().inherit,
            matches!(state, ExperimentState::Assigned { .. })
        );
        assert!(properties.inherited().get(EXPERIMENT_PROPERTY).is_none());
        assert!(properties
            .inherited_identity()
            .get(EXPERIMENT_PROPERTY)
            .is_none());
        let set: Vec<_> = (0..CUSTOM_PROPERTIES_MAX)
            .map(|i| json!({"name": format!("custom{i}"), "value": "text"}))
            .collect();
        let update: SessionPropertiesUpdate = serde_json::from_value(json!({"set": set})).unwrap();
        update.apply(&mut properties).unwrap();
        let extra: SessionPropertiesUpdate =
            serde_json::from_value(json!({"set": [{"name": "extra", "value": "text"}]})).unwrap();
        assert!(extra.apply(&mut properties).is_err());
        assert_eq!(experiment_state(&record).unwrap(), Some(state));
    }
}

#[test]
fn experiment_old_format_reader_and_unrelated_writer_preserve_internal_key() {
    // Frozen old-format representation: arbitrary property names and flattened
    // entry attributes, with no knowledge of experiment state or validation.
    #[derive(Serialize, Deserialize)]
    struct OldProperty {
        value: Value,
        #[serde(default)]
        inherit: bool,
        #[serde(flatten)]
        other: BTreeMap<String, Value>,
    }
    let original = metadata(ExperimentState::Assigned {
        label: "trial".into(),
        arm: ExperimentArm::Baseline,
    });
    let stored = &original.extensions[SESSION_PROPERTIES_NAMESPACE];
    let mut old: BTreeMap<String, OldProperty> = serde_json::from_value(stored.clone()).unwrap();
    old.insert(
        "git_branch".into(),
        OldProperty {
            value: json!("main"),
            inherit: true,
            other: BTreeMap::new(),
        },
    );
    let rewritten = serde_json::to_value(old).unwrap();
    assert_eq!(rewritten[EXPERIMENT_PROPERTY], stored[EXPERIMENT_PROPERTY]);
    let mut record = original.clone();
    record
        .extensions
        .insert(SESSION_PROPERTIES_NAMESPACE.into(), rewritten);
    record.validate("test").unwrap();
    assert_eq!(
        experiment_state(&record).unwrap(),
        experiment_state(&original).unwrap()
    );
}

#[test]
fn experiment_legacy_user_values_never_confer_ownership() {
    let mut record = metadata(ExperimentState::Pending);
    for forged in [
        json!("arbitrary text"),
        json!({"anything": [1, 2]}),
        json!({"state": "assigned", "label": "trial", "arm": "variant"}),
    ] {
        record.extensions.insert(
            SESSION_PROPERTIES_NAMESPACE.into(),
            json!({"experiment": {"value": "user text", "inherit": true}}),
        );
        record
            .extensions
            .insert("dev.harnx.experiment".into(), forged.clone());
        record.validate("test").unwrap();
        assert_eq!(experiment_state(&record).unwrap(), None);
        let mut properties = session_properties(&record).unwrap();
        let update: SessionPropertiesUpdate = serde_json::from_value(
            json!({"set": [{"name": "experiment", "value": "new user text"}]}),
        )
        .unwrap();
        update.apply(&mut properties).unwrap();
        assert_eq!(properties.text("experiment"), Some("new user text"));
        assert_eq!(record.extensions["dev.harnx.experiment"], forged);
    }
    // Metadata validation does not retroactively reject unrelated legacy data.
    record
        .extensions
        .insert(SESSION_PROPERTIES_NAMESPACE.into(), json!({"opaque": 42}));
    record.validate("test").unwrap();
    assert_eq!(experiment_state(&record).unwrap(), None);
}
