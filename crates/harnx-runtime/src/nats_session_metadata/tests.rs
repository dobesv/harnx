use super::store::validate_extensions;
use super::*;
use harnx_core::agent_config::AgentVariables;
use serde_json::Value;
use std::collections::BTreeMap;

fn metadata() -> SessionMetadata {
    SessionMetadata::new(
        "session-1",
        SessionInitializer::named("metis", AgentVariables::default()),
    )
}

#[test]
fn old_session_overrides_without_bash_tools_deserialize() {
    let overrides: SessionOverrides =
        serde_json::from_value(serde_json::json!({"use_tools": ["fs_read"]})).unwrap();
    assert_eq!(overrides.use_tools, Some(vec!["fs_read".to_string()]));
    assert_eq!(overrides.bash_tools, None);
}

#[test]
fn canonical_keys_reserve_future_read_cursor_namespace() {
    assert_eq!(metadata_key("s1"), "sessions/s1/meta");
    assert_eq!(activity_key("s1"), "sessions/s1/activity");
    assert_eq!(read_cursor_key("s1", "alice"), "sessions/s1/read/alice");
}

#[test]
fn metadata_round_trip_preserves_identity_and_private_values() {
    let mut value = metadata();
    value.variables.insert("TOKEN".into(), "secret".into());
    value
        .extensions
        .insert("example".into(), serde_json::json!({"x": 1}));
    let encoded = serde_json::to_vec(&value).unwrap();
    let decoded: SessionMetadata = serde_json::from_slice(&encoded).unwrap();
    decoded.validate("session-1").unwrap();
    assert_eq!(decoded, value);
}

#[test]
fn metadata_written_by_the_execution_control_gate_still_loads() {
    // `SessionMetadata` denies unknown fields, and records written while the
    // worker committed through the execution-control gate carry a
    // `worker_projection` object. Reading one must not fail, and re-writing it
    // must drop the key.
    let mut record = serde_json::to_value(metadata()).unwrap();
    record.as_object_mut().unwrap().insert(
        "worker_projection".into(),
        serde_json::json!({
            "gate_root": {"session_id": "metis/session-1", "execution_id": "exec-1"},
            "commit_id": "commit-1",
            "sequence": 7,
        }),
    );

    let decoded: SessionMetadata = serde_json::from_value(record).unwrap();
    decoded.validate("session-1").unwrap();
    let rewritten = serde_json::to_value(&decoded).unwrap();
    assert!(rewritten.get("worker_projection").is_none());
}

#[test]
fn initializer_persists_a_private_tool_context_snapshot() {
    let mut context = ToolContext::default();
    context.values.insert(
        "sandbox".to_string(),
        serde_json::json!({"sandbox_id": "sandbox-1"}),
    );
    let value = SessionMetadata::new(
        "session-context",
        SessionInitializer::named("metis", AgentVariables::default())
            .with_tool_context(context.clone()),
    );
    assert_eq!(tool_context(&value).unwrap(), context);

    let redacted = RedactedSessionMetadata::new(
        MetadataRecord {
            metadata: value,
            revision: 1,
        },
        None,
    );
    assert!(!serde_json::to_string(&redacted)
        .unwrap()
        .contains(TOOL_CONTEXT_NAMESPACE));
}

#[test]
fn redacted_metadata_omits_where_the_log_is_kept() {
    let init = SessionInitializer::named("metis", AgentVariables::default())
        .with_log_layout(crate::session_log_layout::SessionLogLayout::Cohort)
        .unwrap();
    let value = SessionMetadata::new("session-log", init);
    assert!(value.extensions.contains_key(SESSION_LOG_NAMESPACE));

    let redacted = RedactedSessionMetadata::new(
        MetadataRecord {
            metadata: value,
            revision: 1,
        },
        None,
    );
    assert!(!serde_json::to_string(&redacted)
        .unwrap()
        .contains(SESSION_LOG_NAMESPACE));
}

#[test]
fn metadata_rejects_an_unknown_private_tool_context_version() {
    let mut value = metadata();
    value.extensions.insert(
        TOOL_CONTEXT_NAMESPACE.to_string(),
        serde_json::json!({"version": TOOL_CONTEXT_VERSION + 1, "values": {}}),
    );

    assert!(value
        .validate(&value.session_id)
        .unwrap_err()
        .to_string()
        .contains("unsupported tool context version"));
}

#[test]
fn metadata_rejects_identity_and_extension_size_violations() {
    let value = metadata();
    assert!(value.validate("different").is_err());

    let mut extensions = BTreeMap::new();
    extensions.insert(
        "large".into(),
        Value::String("x".repeat(EXTENSION_NAMESPACE_MAX_BYTES + 1)),
    );
    assert!(validate_extensions(&extensions).is_err());
}

#[test]
fn redacted_view_hides_inline_instructions_and_variable_values() {
    let mut value = SessionMetadata::new(
        "private-session",
        SessionInitializer::inline(
            "private inline instructions",
            AgentVariables::from_iter([("TOKEN".to_string(), "secret-value".to_string())]),
            SessionOverrides::default(),
        ),
    );
    value.title.value = Some("Public title".to_string());
    value.extensions.insert(
        harnx_core::execution_context::EXECUTION_CONTEXT_NAMESPACE.to_string(),
        serde_json::json!({
            "version": 1,
            "contexts": [{
                "version": 1,
                "observed_at": "2026-08-28T00:00:00Z",
                "workspace_root": "/private/workspace",
                "working_directory": "/private/workspace/repo",
                "repository": {
                    "worktree_root": "/private/workspace/repo",
                    "branch": "feature",
                    "remotes": [{
                        "name": "origin",
                        "repository": "github.com/acme/repo",
                        "primary": true
                    }]
                },
                "provenance": {
                    "server_scope": "private-scope",
                    "server_identity": "private-server",
                    "tool_name": "read",
                    "call_id": "private-call",
                    "worker_received_at": "2026-08-28T00:00:00Z"
                }
            }]
        }),
    );
    let redacted = RedactedSessionMetadata::new(
        MetadataRecord {
            metadata: value,
            revision: 11,
        },
        None,
    );
    let json = serde_json::to_string(&redacted).unwrap();
    assert!(!json.contains("private inline instructions"));
    assert!(!json.contains("secret-value"));
    assert!(json.contains("TOKEN"));
    assert!(json.contains("Public title"));
    assert!(json.contains("github.com/acme/repo"));
    assert!(json.contains("feature"));
    assert!(!json.contains("/private/workspace"));
    assert!(!json.contains("private-scope"));
    assert!(!json.contains(harnx_core::execution_context::EXECUTION_CONTEXT_NAMESPACE));
    assert!(json.contains("\"revision\":11"));
}

#[test]
fn typed_patch_rejects_identity_mutations() {
    let error = serde_json::from_value::<SessionMetadataPatch>(serde_json::json!({
        "session_id": "different"
    }))
    .expect_err("identity fields are not patchable");
    assert!(error.to_string().contains("unknown field"));
}

#[test]
fn initializer_uses_remote_identity_and_cli_variables() {
    let variables = AgentVariables::from_iter([("TOKEN".to_string(), "secret".to_string())]);
    let config = crate::config::Config {
        remote_agent: Some(("atlas".to_string(), "production".to_string())),
        agent_variables: Some(variables.clone()),
        ..Default::default()
    };

    let initializer = SessionInitializer::from_config(&config).unwrap();
    assert_eq!(
        initializer,
        SessionInitializer::named("atlas", variables.clone())
    );
    assert_eq!(
        SessionInitializer::named_from_config("atlas", &config),
        SessionInitializer::named("atlas", variables)
    );
}

#[test]
fn initializer_mismatch_error_redacts_inline_instructions() {
    let metadata = SessionMetadata::new(
        "private-session",
        SessionInitializer::inline(
            "stored private instructions",
            AgentVariables::default(),
            SessionOverrides::default(),
        ),
    );
    let requested = SessionInitializer::inline(
        "requested private instructions",
        AgentVariables::default(),
        SessionOverrides::default(),
    );

    let error = metadata
        .validate_initializer(&requested)
        .expect_err("different inline instructions must not match");
    let message = error.to_string();

    assert!(message.contains("existing inline agent, requested inline agent"));
    assert!(!message.contains("stored private instructions"));
    assert!(!message.contains("requested private instructions"));
}

fn creation_patch(payload: Value) -> SessionMetadataPatch {
    serde_json::from_value(payload).expect("test patch payload is valid")
}

fn pinned_overrides() -> SessionOverrides {
    SessionOverrides {
        model: Some("test:pinned-model".to_string()),
        temperature: Some(0.2),
        use_tools: Some(vec!["fs_read".to_string()]),
        model_fallbacks: vec!["test:first-fallback".to_string()],
        ..Default::default()
    }
}

#[test]
fn initializer_metadata_patch_sets_title_variables_and_overrides() {
    let patch = creation_patch(serde_json::json!({
        "title": {"value": "  Batch run  ", "manual": true},
        "variables": {"BATCH": "nightly"},
        "overrides": {"model": "test:reserved-model"}
    }));
    let mut initializer = SessionInitializer::named("metis", AgentVariables::default());
    initializer.overrides = SessionOverrides {
        temperature: Some(0.2),
        ..Default::default()
    };
    let metadata = SessionMetadata::new("session-1", initializer.with_metadata_patch(patch));

    assert_eq!(metadata.title.value.as_deref(), Some("Batch run"));
    assert!(metadata.title.manual);
    assert_eq!(metadata.variables.len(), 1);
    assert_eq!(
        metadata.variables.get("BATCH").map(String::as_str),
        Some("nightly")
    );
    // Supplied overrides replace the initializer's pins wholesale.
    assert_eq!(
        metadata.overrides.model.as_deref(),
        Some("test:reserved-model")
    );
    assert_eq!(metadata.overrides.temperature, None);
    metadata.validate("session-1").unwrap();
}

#[test]
fn initializer_metadata_patch_preserves_defaults_identity_and_extensions() {
    let variables = AgentVariables::from_iter([("KEEP".to_string(), "yes".to_string())]);
    let mut base = SessionInitializer::named("metis", variables.clone());
    base.overrides = pinned_overrides();
    base.parent = Some(ParentLink {
        session_id: "parent-1".to_string(),
        tool_call_id: "call-1".to_string(),
    });
    base = base.with_user_id("owner");

    // Both a missing patch and an explicit `{}` must construct identical
    // defaults: the patch is optional and each of its fields is too.
    for patch in [None, Some(SessionMetadataPatch::default())] {
        let mut initializer = base.clone();
        if let Some(patch) = patch {
            initializer = initializer.with_metadata_patch(patch);
        }
        let metadata = SessionMetadata::new("session-1", initializer.clone());
        assert_eq!(metadata.title, SessionTitle::default());
        assert_eq!(metadata.variables, variables);
        assert_eq!(metadata.overrides, pinned_overrides());
        assert_eq!(
            metadata.agent,
            SessionAgentSource::Named {
                name: "metis".to_string()
            }
        );
        assert_eq!(metadata.parent, initializer.parent);
        assert_eq!(metadata.worker_fence_token, 0);
        let properties = session_properties(&metadata).unwrap();
        assert_eq!(properties.text("user_id"), Some("owner"));
        metadata.validate("session-1").unwrap();
    }
}

#[test]
fn initializer_patch_title_trims_clears_and_honors_manual() {
    for (title, value, manual) in [
        (
            serde_json::json!({"value": "  Trimmed  ", "manual": true}),
            Some("Trimmed"),
            true,
        ),
        (
            serde_json::json!({"value": "  Trimmed  ", "manual": false}),
            Some("Trimmed"),
            false,
        ),
        // `manual` defaults to false, exactly like a PATCH payload.
        (serde_json::json!({"value": "Auto"}), Some("Auto"), false),
        // A blank title clears the record and never keeps a manual flag.
        (
            serde_json::json!({"value": "   ", "manual": true}),
            None,
            false,
        ),
        (
            serde_json::json!({"value": null, "manual": true}),
            None,
            false,
        ),
    ] {
        let patch = creation_patch(serde_json::json!({"title": title}));
        let metadata = SessionMetadata::new(
            "session-1",
            SessionInitializer::named("metis", AgentVariables::default())
                .with_metadata_patch(patch),
        );
        assert_eq!(metadata.title.value.as_deref(), value);
        assert_eq!(metadata.title.manual, manual);
        assert_eq!(metadata.title.last_updated_tokens, 0);
    }
}

#[test]
fn initializer_patch_replaces_supplied_pins_and_preserves_omitted_ones() {
    let variables = AgentVariables::from_iter([("KEEP".to_string(), "yes".to_string())]);
    let mut base = SessionInitializer::named("metis", variables.clone());
    base.overrides = pinned_overrides();

    // A supplied override set replaces the populated pins.
    let patch = creation_patch(serde_json::json!({"overrides": {"temperature": 0.9}}));
    let metadata = SessionMetadata::new("session-1", base.clone().with_metadata_patch(patch));
    assert_eq!(metadata.overrides.temperature, Some(0.9));
    assert_eq!(metadata.overrides.model, None);
    assert_eq!(metadata.overrides.use_tools, None);
    assert!(metadata.overrides.model_fallbacks.is_empty());
    // Omitted overrides preserve them, while supplied variables replace.
    let patch = creation_patch(serde_json::json!({"variables": {"BATCH": "nightly"}}));
    let metadata = SessionMetadata::new("session-1", base.with_metadata_patch(patch));
    assert_eq!(metadata.overrides, pinned_overrides());
    assert_eq!(metadata.variables.len(), 1);
    assert_eq!(
        metadata.variables.get("BATCH").map(String::as_str),
        Some("nightly")
    );
}

#[test]
fn creation_manual_title_maps_to_the_loaded_worker_sentinel() {
    // A creation-patch manual title persists as `manual: true` with
    // `last_updated_tokens: 0`; the worker load bridge (base_session, and
    // session_turn's hydration) maps manual to usize::MAX so title
    // generation never fires for it.
    let patch = creation_patch(serde_json::json!({
        "title": {"value": "Batch run", "manual": true}
    }));
    let metadata = SessionMetadata::new(
        "session-1",
        SessionInitializer::named("metis", AgentVariables::default()).with_metadata_patch(patch),
    );
    assert_eq!(metadata.title.last_updated_tokens, 0);
    let session = metadata.base_session();
    assert_eq!(session.title.as_deref(), Some("Batch run"));
    assert_eq!(session.title_last_updated_tokens, usize::MAX);
    assert!(!session.need_title_at_turn_end(1));
}

#[test]
fn patched_initializer_construction_matches_the_shared_patch_helper() {
    let patch = creation_patch(serde_json::json!({
        "title": {"value": "  Batch run  ", "manual": true},
        "variables": {"BATCH": "nightly"},
        "overrides": {"model": "test:reserved-model"}
    }));
    let variables = AgentVariables::from_iter([("KEEP".to_string(), "yes".to_string())]);
    let via_initializer = SessionMetadata::new(
        "session-1",
        SessionInitializer::named("metis", variables.clone()).with_metadata_patch(patch.clone()),
    );
    let mut via_helper =
        SessionMetadata::new("session-1", SessionInitializer::named("metis", variables));
    super::view::apply_typed_patch(&mut via_helper, &patch);
    assert_eq!(via_initializer.title, via_helper.title);
    assert_eq!(via_initializer.variables, via_helper.variables);
    assert_eq!(via_initializer.overrides, via_helper.overrides);
}
