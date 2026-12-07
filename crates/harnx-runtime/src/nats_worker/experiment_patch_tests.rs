//! Runtime composition tests for experiment treatment + caller `patches`:
//! `install_session_metadata_agent` applies a matching assigned variant before
//! caller `patches`, leaves pending/none/legacy sessions on baseline, pins
//! mismatched-label telemetry with `applied: false`, and leaves
//! `apply_session_agent_patches` caller-only for operator identity restamp.

use super::agent_patch_tests::AgentFixture;
use super::daemon::install_session_metadata_agent;
use crate::config::{Config, ConfigLock};
use crate::nats_session_metadata::{
    experiment_state, ExperimentArm, ExperimentState, SessionInitializer, SessionMetadata,
    SessionOverrides, EXPERIMENT_PROPERTY, SESSION_PROPERTIES_NAMESPACE,
};
use crate::test_environment::{env_lock, EnvGuard};
use harnx_core::agent_config::{AgentVariables, ExperimentTelemetry};
use harnx_core::require_nextest;
use harnx_core::user_principals::{from_resolved, UserPrincipals};
use std::sync::Arc;
use tokio::sync::MutexGuard;

struct ScopedAgentFixture {
    fixture: AgentFixture,
    _restore_env: EnvGuard,
    _lock: MutexGuard<'static, ()>,
}

impl ScopedAgentFixture {
    fn open(agent_markdown: &str) -> Self {
        let lock = env_lock();
        let restore_env = EnvGuard::remove("HARNX_CONFIG_DIR");
        let fixture = AgentFixture::open(agent_markdown);
        Self {
            fixture,
            _restore_env: restore_env,
            _lock: lock,
        }
    }

    fn global(&self) -> Arc<ConfigLock> {
        self.fixture.global()
    }

    fn metadata(&self, principals: &UserPrincipals) -> SessionMetadata {
        self.fixture.metadata(principals)
    }
}

struct PackageAgentFixture {
    config: Config,
    _temp: tempfile::TempDir,
    _env: EnvGuard,
    _lock: MutexGuard<'static, ()>,
}

impl PackageAgentFixture {
    fn open(agent_markdown: &str) -> Self {
        let lock = env_lock();
        let temp = tempfile::TempDir::new().unwrap();
        let config_dir = temp.path();
        let agents_dir = config_dir.join("packages/demo/agents");
        std::fs::create_dir_all(&agents_dir).unwrap();
        for relative_dir in ["clients", "packages/demo/clients", "packages/other/clients"] {
            let clients_dir = config_dir.join(relative_dir);
            std::fs::create_dir_all(&clients_dir).unwrap();
            std::fs::write(
                clients_dir.join("local.yaml"),
                "type: openai\napi_key: sk-test\nmodels:\n  - name: small\n    type: chat\n    max_input_tokens: 4096\n  - name: baseline\n    type: chat\n    max_input_tokens: 4096\n  - name: fallback\n    type: chat\n    max_input_tokens: 4096\n  - name: vendor/small\n    type: chat\n    max_input_tokens: 4096\n",
            )
            .unwrap();
        }
        std::fs::write(config_dir.join("config.yaml"), "model: local:baseline\n").unwrap();
        std::fs::write(agents_dir.join("tailored.md"), agent_markdown).unwrap();
        let env = EnvGuard::new("HARNX_CONFIG_DIR", config_dir);
        let config = Config::load_from_file(&config_dir.join("config.yaml")).unwrap();
        Self {
            config,
            _temp: temp,
            _env: env,
            _lock: lock,
        }
    }

    fn global(&self) -> Arc<ConfigLock> {
        Arc::new(ConfigLock::new(self.config.clone()))
    }
}

fn developer_principals() -> UserPrincipals {
    from_resolved(
        Some("alice"),
        None,
        &["developers".into(), "engineering".into()],
        &[],
    )
}

fn outsider_principals() -> UserPrincipals {
    from_resolved(Some("mallory"), None, &["finance".into()], &[])
}

fn operator_principals() -> UserPrincipals {
    from_resolved(Some("operator"), None, &[], &[])
}

fn error_chain(error: anyhow::Error) -> String {
    format!("{error:#}")
}

fn agent_markdown(frontmatter: serde_json::Value, body: &str) -> String {
    format!(
        "---\n{}---\n{body}\n",
        serde_yaml::to_string(&frontmatter).unwrap()
    )
}

fn metadata_with(
    agent_name: &str,
    principals: &UserPrincipals,
    variables: AgentVariables,
    overrides: SessionOverrides,
    experiment: Option<ExperimentState>,
) -> SessionMetadata {
    let mut initializer = SessionInitializer::named(agent_name, variables)
        .with_user_id(principals.user_id.as_deref().unwrap_or("anonymous"))
        .with_user_principals(principals);
    initializer.overrides = overrides;
    if let Some(state) = experiment {
        initializer = initializer.with_experiment_state(state).unwrap();
    }
    SessionMetadata::new("experiment-session", initializer)
}

fn assigned(label: &str, arm: ExperimentArm) -> ExperimentState {
    ExperimentState::Assigned {
        label: label.to_owned(),
        arm,
    }
}

fn legacy_metadata(agent_name: &str, principals: &UserPrincipals) -> SessionMetadata {
    let mut metadata = SessionMetadata::new(
        "legacy-experiment-session",
        SessionInitializer::named(agent_name, Default::default()).with_user_principals(principals),
    );
    metadata
        .extensions
        .get_mut(SESSION_PROPERTIES_NAMESPACE)
        .unwrap()
        .as_object_mut()
        .unwrap()
        .remove(EXPERIMENT_PROPERTY);
    metadata
}

fn composition_fixture() -> ScopedAgentFixture {
    let variant_patch = concat!(
        r#".model = "openai:test-model-mini" | .temperature = 0.4"#,
        r#" | .use_tools += ["jira_search"]"#,
        r#" | .bash_tools += ["jira_*"]"#,
        r#" | .variables += [{name: "cohort", description: "Cohort", default: "variant"}]"#,
        r#" | .instructions = "Variant {{ team }}/{{ cohort }} for {{ __user__.user_id }}""#,
    );
    let caller_patch = concat!(
        r#".temperature = 0.2 | if ($user.groups | index("developers")) then"#,
        r#" .instructions = ((.instructions // .prompt) + " [caller-dev]")"#,
        r#" else"#,
        r#" .use_tools |= map(select(. != "fs_read"))"#,
        r#" | .bash_tools |= map(select(. != "fs_*"))"#,
        r#" | .instructions = ((.instructions // .prompt) + " [caller-outsider]")"#,
        r#" end"#,
    );
    let markdown = agent_markdown(
        serde_json::json!({
            "model": "openai:test-model",
            "use_tools": ["fs_read"],
            "bash_tools": ["fs_*"],
            "variables": [{"name": "team", "description": "Owning team", "default": "platform"}],
            "experiment": {
                "label": "trial-v1",
                "patches": variant_patch,
            },
            "patches": caller_patch,
        }),
        "Baseline {{ team }} for {{ __user__.user_id }}",
    );
    ScopedAgentFixture::open(&markdown)
}

#[test]
fn variant_composes_before_caller_for_model_tools_instructions_and_vars() {
    require_nextest();
    let fixture = composition_fixture();
    // Assigned Variant + outsider: variant adds jira tools/var/model/instructions,
    // then caller trims fs tools and appends caller suffix.
    let outsider_global = fixture.global();
    let outsider_variant = metadata_with(
        "tailored",
        &outsider_principals(),
        AgentVariables::default(),
        SessionOverrides {
            temperature: Some(0.6),
            ..Default::default()
        },
        Some(assigned("trial-v1", ExperimentArm::Variant)),
    );
    install_session_metadata_agent(&outsider_global, &outsider_variant).unwrap();
    let agent = outsider_global.read().extract_agent();
    assert_eq!(
        agent.experiment_telemetry(),
        Some(&ExperimentTelemetry {
            label: "trial-v1".into(),
            arm: ExperimentArm::Variant,
            applied: true,
        })
    );
    assert_eq!(agent.model_id(), Some("openai:test-model-mini"));
    assert_eq!(agent.model().id(), "openai:test-model-mini");
    assert_eq!(
        agent.temperature(),
        Some(0.2),
        "caller wins over variant and persisted override"
    );
    assert_eq!(agent.use_tools(), Some(vec!["jira_search".to_string()]));
    assert_eq!(agent.bash_tools(), Some(vec!["jira_*".to_string()]));
    assert_eq!(
        agent.instructions_template(),
        "Variant {{ team }}/{{ cohort }} for {{ __user__.user_id }} [caller-outsider]"
    );
    assert_eq!(
        agent.interpolated_instructions().unwrap().trim(),
        "Variant platform/variant for mallory [caller-outsider]"
    );
}

#[test]
fn variant_added_variable_default_keeps_explicit_session_value() {
    require_nextest();
    let fixture = composition_fixture();
    // Explicit prompt variable from session metadata overrides the variant's new default.
    let explicit_global = fixture.global();
    let explicit_variant = metadata_with(
        "tailored",
        &outsider_principals(),
        AgentVariables::from_iter([("cohort".into(), "explicit-cohort".into())]),
        SessionOverrides::default(),
        Some(assigned("trial-v1", ExperimentArm::Variant)),
    );
    install_session_metadata_agent(&explicit_global, &explicit_variant).unwrap();
    assert_eq!(
        explicit_global
            .read()
            .extract_agent()
            .interpolated_instructions()
            .unwrap()
            .trim(),
        "Variant platform/explicit-cohort for mallory [caller-outsider]"
    );
}

#[test]
fn variant_developer_keeps_added_tools_and_prompt() {
    require_nextest();
    let fixture = composition_fixture();
    // Assigned Variant + developer: keeps fs_read alongside variant-added jira_search.
    let dev_global = fixture.global();
    let dev_variant = metadata_with(
        "tailored",
        &developer_principals(),
        AgentVariables::default(),
        SessionOverrides::default(),
        Some(assigned("trial-v1", ExperimentArm::Variant)),
    );
    install_session_metadata_agent(&dev_global, &dev_variant).unwrap();
    let dev_agent = dev_global.read().extract_agent();
    assert_eq!(
        dev_agent.use_tools(),
        Some(vec!["fs_read".to_string(), "jira_search".to_string()])
    );
    assert_eq!(
        dev_agent.interpolated_instructions().unwrap().trim(),
        "Variant platform/variant for alice [caller-dev]"
    );
}

#[test]
fn baseline_skips_variant_but_keeps_caller_tailoring() {
    require_nextest();
    let fixture = composition_fixture();
    // Assigned Baseline: variant skipped, telemetry pinned applied=false, caller still runs.
    let baseline_global = fixture.global();
    let outsider_baseline = metadata_with(
        "tailored",
        &outsider_principals(),
        AgentVariables::default(),
        SessionOverrides::default(),
        Some(assigned("trial-v1", ExperimentArm::Baseline)),
    );
    install_session_metadata_agent(&baseline_global, &outsider_baseline).unwrap();
    let baseline_agent = baseline_global.read().extract_agent();
    assert_eq!(
        baseline_agent.experiment_telemetry(),
        Some(&ExperimentTelemetry {
            label: "trial-v1".into(),
            arm: ExperimentArm::Baseline,
            applied: false,
        })
    );
    assert_eq!(baseline_agent.model().id(), "openai:test-model");
    assert_eq!(baseline_agent.use_tools(), Some(vec![]));
    assert_eq!(baseline_agent.bash_tools(), Some(vec![]));
    assert_eq!(
        baseline_agent.instructions_template().trim(),
        "Baseline {{ team }} for {{ __user__.user_id }} [caller-outsider]"
    );
    assert_eq!(
        baseline_agent.interpolated_instructions().unwrap().trim(),
        "Baseline platform for mallory [caller-outsider]"
    );
}

#[test]
fn pending_none_and_legacy_sessions_use_baseline_with_caller_patches_only() {
    require_nextest();
    let markdown = agent_markdown(
        serde_json::json!({
            "model": "openai:test-model",
            "experiment": {
                "label": "trial-v1",
                "patches": r#".model = "openai:test-model-mini" | .instructions = "VARIANT""#,
            },
            "patches": r#".use_tools = ["caller_only"]"#,
        }),
        "Baseline instructions",
    );
    let fixture = ScopedAgentFixture::open(&markdown);
    let principals = outsider_principals();

    let cases = [
        fixture.metadata(&principals),
        metadata_with(
            "tailored",
            &principals,
            AgentVariables::default(),
            SessionOverrides::default(),
            Some(ExperimentState::None),
        ),
        legacy_metadata("tailored", &principals),
    ];

    for metadata in cases {
        let global = fixture.global();
        install_session_metadata_agent(&global, &metadata).unwrap();
        let agent = global.read().extract_agent();
        assert!(agent.experiment_telemetry().is_none());
        assert_eq!(agent.model().id(), "openai:test-model");
        assert_eq!(
            agent.instructions_template().trim(),
            "Baseline instructions"
        );
        assert_eq!(agent.use_tools(), Some(vec!["caller_only".to_string()]));
    }
}

#[test]
fn mismatched_or_removed_experiment_label_pins_telemetry_with_applied_false() {
    require_nextest();
    let initial = agent_markdown(
        serde_json::json!({
            "model": "openai:test-model",
            "experiment": {
                "label": "trial-v1",
                "patches": r#".instructions = "V1""#,
            },
            "patches": r#".use_tools = ["caller_kept"]"#,
        }),
        "Baseline",
    );
    let fixture = ScopedAgentFixture::open(&initial);
    let metadata = metadata_with(
        "tailored",
        &outsider_principals(),
        AgentVariables::default(),
        SessionOverrides::default(),
        Some(assigned("trial-v1", ExperimentArm::Variant)),
    );

    let renamed = agent_markdown(
        serde_json::json!({
            "model": "openai:test-model",
            "experiment": {
                "label": "trial-v2",
                "patches": r#".instructions = "WRONG_VARIANT" | .model = "openai:test-model-mini""#,
            },
            "patches": r#".use_tools = ["caller_kept"]"#,
        }),
        "Baseline renamed",
    );
    let removed = agent_markdown(
        serde_json::json!({
            "model": "openai:test-model",
            "patches": r#".use_tools = ["caller_kept"]"#,
        }),
        "Baseline removed",
    );

    for (updated, expected_template) in
        [(renamed, "Baseline renamed"), (removed, "Baseline removed")]
    {
        std::fs::write(Config::agent_file("tailored"), updated).unwrap();
        let global = fixture.global();
        install_session_metadata_agent(&global, &metadata).unwrap();
        let agent = global.read().extract_agent();
        assert_eq!(
            agent.experiment_telemetry(),
            Some(&ExperimentTelemetry {
                label: "trial-v1".into(),
                arm: ExperimentArm::Variant,
                applied: false,
            })
        );
        assert_eq!(agent.model().id(), "openai:test-model");
        assert_eq!(agent.instructions_template().trim(), expected_template);
        assert_eq!(agent.use_tools(), Some(vec!["caller_kept".to_string()]));
    }
}

#[test]
fn package_relative_model_and_fallbacks_resolve_with_unknown_fallbacks_permitted() {
    require_nextest();
    let markdown = agent_markdown(
        serde_json::json!({
            "model": "local:baseline",
            "model_fallbacks": ["local:baseline"],
            "experiment": {
                "label": "pkg-trial",
                "patches": concat!(
                    r#".model = "local:small""#,
                    r#" | .model_fallbacks = ["local:fallback", "/local:baseline", "other/local:small", "local:vendor/small", "/missing-client:unknown-fallback", "local:unknown-pkg-model"]"#,
                ),
            },
            "patches": ".",
        }),
        "Package agent",
    );
    let fixture = PackageAgentFixture::open(&markdown);

    let variant_meta = metadata_with(
        "demo/tailored",
        &outsider_principals(),
        AgentVariables::default(),
        SessionOverrides::default(),
        Some(assigned("pkg-trial", ExperimentArm::Variant)),
    );
    let variant_global = fixture.global();
    install_session_metadata_agent(&variant_global, &variant_meta).unwrap();
    let variant_agent = variant_global.read().extract_agent();
    assert_eq!(variant_agent.model_id(), Some("demo/local:small"));
    assert_eq!(variant_agent.model().id(), "demo/local:small");
    assert_eq!(
        variant_agent.model_fallbacks(),
        [
            "demo/local:fallback",
            "local:baseline",
            "other/local:small",
            "demo/local:vendor/small",
            "missing-client:unknown-fallback",
            "demo/local:unknown-pkg-model",
        ]
    );

    // Baseline skips variant fallbacks and primary model change.
    let baseline_meta = metadata_with(
        "demo/tailored",
        &outsider_principals(),
        AgentVariables::default(),
        SessionOverrides::default(),
        Some(assigned("pkg-trial", ExperimentArm::Baseline)),
    );
    let baseline_global = fixture.global();
    install_session_metadata_agent(&baseline_global, &baseline_meta).unwrap();
    let baseline_agent = baseline_global.read().extract_agent();
    assert_eq!(baseline_agent.model().id(), "demo/local:baseline");
    assert_eq!(baseline_agent.model_fallbacks(), ["demo/local:baseline"]);

    drop(fixture);
    // Top-level unknown fallback on a non-package agent is also permitted at install time.
    let top_level = ScopedAgentFixture::open(&agent_markdown(
        serde_json::json!({
            "model": "openai:test-model",
            "experiment": {
                "label": "fallback-trial",
                "patches": r#".model_fallbacks = ["missing-client:bogus-fallback"]"#,
            },
        }),
        "Top-level agent",
    ));
    let top_global = top_level.global();
    let top_meta = metadata_with(
        "tailored",
        &outsider_principals(),
        AgentVariables::default(),
        SessionOverrides::default(),
        Some(assigned("fallback-trial", ExperimentArm::Variant)),
    );
    install_session_metadata_agent(&top_global, &top_meta).unwrap();
    let top_agent = top_global.read().extract_agent();
    assert_eq!(top_agent.model().id(), "openai:test-model");
    assert_eq!(
        top_agent.model_fallbacks(),
        ["missing-client:bogus-fallback"]
    );
}

#[test]
fn invalid_final_primary_model_fails_while_caller_overwritten_invalid_variant_model_succeeds() {
    require_nextest();
    let unrecovered = agent_markdown(
        serde_json::json!({
            "model": "openai:test-model",
            "experiment": {
                "label": "bad-model-trial",
                "patches": r#".model = "missing-client:missing-model""#,
            },
            "patches": r#".instructions = "caller ran""#,
        }),
        "Baseline",
    );
    let fixture = ScopedAgentFixture::open(&unrecovered);
    let variant_meta = metadata_with(
        "tailored",
        &outsider_principals(),
        AgentVariables::default(),
        SessionOverrides::default(),
        Some(assigned("bad-model-trial", ExperimentArm::Variant)),
    );
    let failed_global = fixture.global();
    let error = install_session_metadata_agent(&failed_global, &variant_meta).unwrap_err();
    let message = error_chain(error);
    assert!(message.contains("tailored"), "{message}");
    assert!(
        message.contains("Unknown chat model 'missing-client:missing-model'"),
        "{message}"
    );

    // Baseline arm does not apply the invalid variant model and succeeds.
    let baseline_meta = metadata_with(
        "tailored",
        &outsider_principals(),
        AgentVariables::default(),
        SessionOverrides::default(),
        Some(assigned("bad-model-trial", ExperimentArm::Baseline)),
    );
    let baseline_global = fixture.global();
    install_session_metadata_agent(&baseline_global, &baseline_meta).unwrap();
    assert_eq!(
        baseline_global.read().extract_agent().model().id(),
        "openai:test-model"
    );

    // Caller patch overwriting the invalid variant model resolves cleanly after composition.
    let overwritten = agent_markdown(
        serde_json::json!({
            "model": "openai:test-model",
            "experiment": {
                "label": "bad-model-trial",
                "patches": r#".model = "missing-client:missing-model" | .instructions = "variant body""#,
            },
            "patches": r#".model = "openai:test-model-mini""#,
        }),
        "Baseline",
    );
    std::fs::write(Config::agent_file("tailored"), overwritten).unwrap();
    let ok_global = fixture.global();
    install_session_metadata_agent(&ok_global, &variant_meta).unwrap();
    let ok_agent = ok_global.read().extract_agent();
    assert_eq!(ok_agent.model_id(), Some("openai:test-model-mini"));
    assert_eq!(ok_agent.model().id(), "openai:test-model-mini");
    assert_eq!(ok_agent.instructions_template(), "variant body");
    assert_eq!(
        ok_agent.experiment_telemetry(),
        Some(&ExperimentTelemetry {
            label: "bad-model-trial".into(),
            arm: ExperimentArm::Variant,
            applied: true,
        })
    );
}

#[test]
fn variant_and_caller_patches_reject_immutable_name_caller_patches_and_declaration_edits() {
    require_nextest();
    let variant_cases = [
        (r#".name = "other""#, "must not change the agent `name`"),
        (r#".patches = ["."]"#, "must not change caller `patches`"),
        ("del(.patches)", "must not change caller `patches`"),
        (
            "del(.experiment)",
            "must not change the experiment declaration",
        ),
        (
            r#".experiment.label = "other""#,
            "must not change the experiment declaration",
        ),
        (
            r#".experiment.patches = ["."]"#,
            "must not change the experiment declaration",
        ),
    ];

    for (variant_patch, expected_error) in variant_cases {
        let markdown = agent_markdown(
            serde_json::json!({
                "model": "openai:test-model",
                "experiment": {
                    "label": "trial-v1",
                    "patches": variant_patch,
                },
                "patches": r#".use_tools = ["caller"]"#,
            }),
            "Body",
        );
        let fixture = ScopedAgentFixture::open(&markdown);
        let metadata = metadata_with(
            "tailored",
            &outsider_principals(),
            AgentVariables::default(),
            SessionOverrides::default(),
            Some(assigned("trial-v1", ExperimentArm::Variant)),
        );
        let error = install_session_metadata_agent(&fixture.global(), &metadata).unwrap_err();
        let message = error_chain(error);
        assert!(message.contains("tailored"), "{variant_patch}: {message}");
        assert!(
            message.contains(expected_error),
            "{variant_patch}: {message}"
        );
    }

    let caller_cases = [
        (r#".name = "other""#, "must not change the agent `name`"),
        (
            "del(.experiment)",
            "must not change the experiment declaration",
        ),
        (
            r#".experiment.label = "other""#,
            "must not change the experiment declaration",
        ),
        (
            r#".experiment.patches = ["."]"#,
            "must not change the experiment declaration",
        ),
    ];

    for (caller_patch, expected_error) in caller_cases {
        for arm in [ExperimentArm::Baseline, ExperimentArm::Variant] {
            let markdown = agent_markdown(
                serde_json::json!({
                    "model": "openai:test-model",
                    "experiment": {
                        "label": "trial-v1",
                        "patches": r#".instructions = "variant""#,
                    },
                    "patches": caller_patch,
                }),
                "Body",
            );
            let fixture = ScopedAgentFixture::open(&markdown);
            let metadata = metadata_with(
                "tailored",
                &outsider_principals(),
                AgentVariables::default(),
                SessionOverrides::default(),
                Some(assigned("trial-v1", arm)),
            );
            let error = install_session_metadata_agent(&fixture.global(), &metadata).unwrap_err();
            let message = error_chain(error);
            assert!(message.contains("tailored"), "{caller_patch}: {message}");
            assert!(
                message.contains(expected_error),
                "{caller_patch}: {message}"
            );
        }
    }
}

#[test]
fn operator_identity_restamp_applies_caller_patches_only_without_reapplying_variant() {
    require_nextest();
    let markdown = agent_markdown(
        serde_json::json!({
            "model": "openai:test-model",
            "use_tools": ["base_tool"],
            "experiment": {
                "label": "trial-v1",
                "patches": r#".instructions = ((.instructions // .prompt) + " [variant]") | .use_tools += ["variant_tool"]"#,
            },
            "patches": concat!(
                r#"if $user.user_id == "operator" then"#,
                r#" .use_tools += ["op_tool"] | .instructions = ((.instructions // .prompt) + " [op]")"#,
                r#" else"#,
                r#" .use_tools += ["owner_tool"] | .instructions = ((.instructions // .prompt) + " [owner]")"#,
                r#" end"#,
            ),
        }),
        "Base",
    );
    let fixture = ScopedAgentFixture::open(&markdown);
    let owner = developer_principals();
    let metadata = metadata_with(
        "tailored",
        &owner,
        AgentVariables::default(),
        SessionOverrides::default(),
        Some(assigned("trial-v1", ExperimentArm::Variant)),
    );
    let global = fixture.global();

    install_session_metadata_agent(&global, &metadata).unwrap();
    {
        let cfg = global.read();
        let installed = cfg.extract_agent();
        assert_eq!(installed.instructions_template(), "Base [variant] [owner]");
        assert_eq!(
            installed.use_tools(),
            Some(vec![
                "base_tool".to_string(),
                "variant_tool".to_string(),
                "owner_tool".to_string(),
            ])
        );
    }

    let operator = operator_principals();
    global
        .write()
        .apply_session_agent_patches(&operator, &metadata.variables)
        .unwrap();

    let cfg = global.read();
    let restamped = cfg.extract_agent();
    assert_eq!(
        restamped.instructions_template(),
        "Base [variant] [owner] [op]",
        "variant patch must not execute a second time during operator restamp"
    );
    assert_eq!(
        restamped
            .instructions_template()
            .matches("[variant]")
            .count(),
        1
    );
    assert_eq!(
        restamped.use_tools(),
        Some(vec![
            "base_tool".to_string(),
            "variant_tool".to_string(),
            "owner_tool".to_string(),
            "op_tool".to_string(),
        ])
    );
    assert_eq!(restamped.user_principals(), Some(&operator));
    assert_eq!(
        restamped.experiment_telemetry(),
        Some(&ExperimentTelemetry {
            label: "trial-v1".into(),
            arm: ExperimentArm::Variant,
            applied: true,
        })
    );
}

#[test]
fn pending_operator_install_does_not_enroll_and_keeps_pending_metadata() {
    require_nextest();
    let markdown = agent_markdown(
        serde_json::json!({
            "model": "openai:test-model",
            "experiment": {
                "label": "trial-v1",
                "patches": r#".model = "openai:test-model-mini" | .instructions = ((.instructions // .prompt) + " [variant]")"#,
            },
            "patches": r#".instructions = ((.instructions // .prompt) + " [" + ($user.user_id // "anon") + "]")"#,
        }),
        "Base",
    );
    let fixture = ScopedAgentFixture::open(&markdown);
    let metadata = fixture.metadata(&developer_principals());
    assert_eq!(
        experiment_state(&metadata).unwrap(),
        Some(ExperimentState::Pending)
    );

    let global = fixture.global();
    install_session_metadata_agent(&global, &metadata).unwrap();
    let operator = operator_principals();
    global
        .write()
        .apply_session_agent_patches(&operator, &metadata.variables)
        .unwrap();

    assert_eq!(
        experiment_state(&metadata).unwrap(),
        Some(ExperimentState::Pending),
        "operator install/restamp must never enroll a pending session"
    );
    let agent = global.read().extract_agent();
    assert!(agent.experiment_telemetry().is_none());
    assert_eq!(agent.model().id(), "openai:test-model");
    assert!(!agent.instructions_template().contains("[variant]"));
    assert_eq!(agent.instructions_template(), "Base [alice] [operator]");
    assert_eq!(agent.user_principals(), Some(&operator));
}
