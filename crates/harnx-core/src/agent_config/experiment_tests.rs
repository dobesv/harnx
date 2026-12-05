use super::*;
use serde_json::json;

#[test]
fn experiment_parses_string_and_list_in_both_config_forms() {
    for patches in [
        json!(".model = \"alternate\""),
        json!([
            ".model = \"alternate\"",
            ".instructions = ($user.user_id // \"anonymous\")"
        ]),
    ] {
        let value = json!({"experiment": {"label": "prompt-v2", "patches": patches}});
        let config: AgentConfig = serde_json::from_value(value.clone()).unwrap();
        let front: AgentFrontMatter = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(config.experiment(), front.experiment.as_ref());
        assert_eq!(config.experiment().unwrap().label, "prompt-v2");
        let markdown = format!("---\n{}---\nPrompt", serde_yaml::to_string(&value).unwrap());
        let parsed = AgentConfig::from_markdown("test", &markdown).unwrap();
        let exported = parsed.export().unwrap();
        let reparsed = AgentConfig::from_markdown("test", &exported).unwrap();
        assert_eq!(parsed.experiment(), reparsed.experiment());
        assert!(exported.contains("experiment:"));
    }
    assert!(AgentConfig::default().experiment().is_none());
    assert!(!AgentConfig::default()
        .export()
        .unwrap()
        .contains("experiment:"));
}

#[test]
fn experiment_rejects_invalid_declarations_in_both_config_forms() {
    for declaration in [
        json!({"label": "", "patches": "."}),
        json!({"label": " \n\t", "patches": "."}),
        json!({"patches": "."}),
        json!({"label": "trial"}),
        json!({"label": 12, "patches": "."}),
        json!({"label": "trial", "patches": 12}),
        json!({"label": "trial", "patches": ".model ="}),
        json!({"label": "trial", "patches": "$unknown"}),
        json!({"label": "trial", "patches": ".", "weight": 50}),
    ] {
        let value = json!({"experiment": declaration});
        assert!(
            serde_json::from_value::<AgentConfig>(value.clone()).is_err(),
            "{value}"
        );
        assert!(
            serde_json::from_value::<AgentFrontMatter>(value.clone()).is_err(),
            "{value}"
        );
        let markdown = format!("---\n{}---\nPrompt", serde_yaml::to_string(&value).unwrap());
        assert!(
            AgentConfig::from_markdown("test", &markdown).is_err(),
            "{value}"
        );
    }
}

#[test]
fn experiment_runtime_telemetry_survives_patches_but_not_serde() {
    let mut config: AgentConfig = serde_json::from_value(json!({
        "name": "test", "patches": ".temperature = 0.2",
        "experiment": {"label": "trial", "patches": ".instructions = \"variant\""}
    }))
    .unwrap();
    let telemetry = ExperimentTelemetry {
        label: "trial".into(),
        arm: ExperimentArm::Baseline,
        applied: false,
    };
    config.set_experiment_telemetry(Some(telemetry.clone()));
    config
        .apply_user_patches(&crate::user_principals::anonymous())
        .unwrap();
    assert_eq!(config.experiment_telemetry(), Some(&telemetry));
    let serialized = serde_json::to_value(&config).unwrap();
    assert!(serialized.get("experiment_telemetry").is_none());
    let decoded: AgentConfig = serde_json::from_value(serialized).unwrap();
    assert!(decoded.experiment_telemetry().is_none());
    assert_eq!(decoded.experiment(), config.experiment());
}

#[test]
fn experiment_declaration_is_immutable_to_caller_patches() {
    for patch in [
        "del(.experiment)",
        ".experiment.label = \"other\"",
        ".experiment.patches = [\".\"]",
    ] {
        let mut config: AgentConfig = serde_json::from_value(json!({
            "name": "test", "patches": patch,
            "experiment": {"label": "trial", "patches": ".instructions = \"variant\""}
        }))
        .unwrap();
        let before = config.experiment().cloned();
        let error = config
            .apply_user_patches(&crate::user_principals::anonymous())
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("must not change the experiment declaration"),
            "{error:#}"
        );
        assert_eq!(config.experiment(), before.as_ref());
    }
}

#[test]
fn experiment_state_wire_shapes_are_strict() {
    for value in [
        json!({"state": "pending"}),
        json!({"state": "none"}),
        json!({"state": "assigned", "label": "trial", "arm": "baseline"}),
        json!({"state": "assigned", "label": "trial", "arm": "variant"}),
    ] {
        let state: ExperimentState = serde_json::from_value(value.clone()).unwrap();
        state.validate().unwrap();
        assert_eq!(serde_json::to_value(state).unwrap(), value);
    }
    for value in [
        json!({"state": "unknown"}),
        json!({"state": "pending", "label": "trial"}),
        json!({"state": "assigned", "label": " ", "arm": "baseline"}),
        json!({"state": "assigned", "label": "trial", "arm": "other"}),
        json!({"state": "assigned", "label": "trial"}),
        json!(null),
    ] {
        assert!(
            serde_json::from_value::<ExperimentState>(value.clone()).is_err(),
            "{value}"
        );
    }
}

#[test]
fn experiment_patch_stage_preserves_runtime_and_composes_before_caller() {
    let mut config: AgentConfig = serde_json::from_value(json!({
        "name": "test", "instructions": "base", "patches": ".instructions += \" caller\"",
        "experiment": {"label": "trial", "patches": ".instructions += (\" \" + ($user.user_id // \"anonymous\"))"}
    })).unwrap();
    let user = crate::user_principals::from_resolved(Some("owner"), None, &[], &[]);
    config.set_user_principals(Some(user.clone()));
    let telemetry = ExperimentTelemetry {
        label: "trial".into(),
        arm: ExperimentArm::Variant,
        applied: true,
    };
    config.set_experiment_telemetry(Some(telemetry.clone()));
    config
        .shared_variables
        .insert("kept".into(), "value".into());
    config.apply_experiment_patches(&user).unwrap();
    config.apply_user_patches(&user).unwrap();
    assert_eq!(config.instructions_template(), "base owner caller");
    assert_eq!(config.user_principals(), Some(&user));
    assert_eq!(config.experiment_telemetry(), Some(&telemetry));
    assert_eq!(
        config.shared_variables.get("kept").map(String::as_str),
        Some("value")
    );
}

#[test]
fn experiment_patch_stage_rejects_immutable_edits_and_bad_outputs_atomically() {
    for patch in [
        ".name = \"other\"",
        ".patches = []",
        "del(.experiment)",
        ".experiment.label = \"other\"",
        ".experiment.patches = []",
        "null",
        "[]",
        "empty",
        "., .",
        ".instructions = \"changed\" | error(\"bad\")",
    ] {
        let mut config: AgentConfig = serde_json::from_value(json!({
            "name": "test", "instructions": "base", "patches": ".temperature = 0.2",
            "experiment": {"label": "trial", "patches": patch}
        }))
        .unwrap();
        let before = serde_json::to_value(&config).unwrap();
        let telemetry = ExperimentTelemetry {
            label: "trial".into(),
            arm: ExperimentArm::Variant,
            applied: true,
        };
        config.set_experiment_telemetry(Some(telemetry.clone()));
        let error = config
            .apply_experiment_patches(&crate::user_principals::anonymous())
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("experiment"),
            "{patch}: {error:#}"
        );
        assert_eq!(serde_json::to_value(&config).unwrap(), before, "{patch}");
        assert_eq!(config.experiment_telemetry(), Some(&telemetry));
    }
    AgentConfig::default()
        .apply_experiment_patches(&crate::user_principals::anonymous())
        .unwrap();
}
