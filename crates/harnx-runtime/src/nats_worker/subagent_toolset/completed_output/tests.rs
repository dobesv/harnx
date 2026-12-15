use super::*;

fn fit(value: Value, synthetic: bool) -> Result<Value, ToolInvokeError> {
    let response = value["response"].as_str().unwrap().to_owned();
    let session_id = value["session_id"].as_str().unwrap().to_owned();
    super::fit(value, &response, &session_id, synthetic)
}

fn completed(response: &str) -> Value {
    json!({
        "session_id": "child",
        "response": response,
        "sub_agent": {"agent": "helper", "session_id": "child"},
        "sub_agent_progress": {
            "session_id": "child", "invocation_id": "not-a-prompt-binding",
            "title": "Keep this title unchanged 😀", "usage": {"output_tokens": 77}
        }
    })
}

#[test]
fn fitting_and_exact_cap_results_are_unchanged() {
    let empty = completed("");
    let response = "a".repeat(RESULT_MAX_BYTES - serialized_size(&empty));
    for text in ["", "small ✓", &response] {
        let original = completed(text);
        assert_eq!(fit(original.clone(), false).unwrap(), original);
        assert_eq!(fit(original.clone(), true).unwrap(), original);
    }
    assert_eq!(serialized_size(&completed(&response)), RESULT_MAX_BYTES);
    let over = completed(&(response + "a"));
    let result = fit(over, false).unwrap();
    assert_eq!(result["response_truncated"], true);
    assert!(serialized_size(&result) <= RESULT_MAX_BYTES);
}

#[test]
fn response_only_fitting_preserves_metadata_and_reserves_history_guidance() {
    let response = "\"\\\n😀中".repeat(30_000);
    let original = completed(&response);
    let result = fit(original.clone(), false).unwrap();
    assert_eq!(result["session_id"], original["session_id"]);
    assert_eq!(result["sub_agent"], original["sub_agent"]);
    assert_eq!(result["sub_agent_progress"], original["sub_agent_progress"]);
    assert_eq!(result["response_truncated"], true);
    assert_eq!(result["response_truncation_hint"], HISTORY_HINT);
    assert!(result.get("prompt_id").is_none());
    let prefix = result["response"].as_str().unwrap();
    assert!(!prefix.is_empty());
    assert!(response.starts_with(prefix));
    assert!(prefix.len() < response.len());
    let bytes = serde_json::to_vec(&result).unwrap();
    assert!(bytes.len() <= RESULT_MAX_BYTES);
    assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), result);
}

#[test]
fn synthetic_text_is_bounded_without_claiming_exact_history_recovery() {
    for kind in [
        "timeout",
        "budget_exceeded",
        "repetition",
        "compaction_limit",
    ] {
        let mut original = completed(&"synthetic😀\"".repeat(30_000));
        original["termination"] = json!({"kind": kind, "retry_hint": "Do not retry unchanged"});
        let result = fit(original.clone(), true).unwrap();
        assert_eq!(result["termination"], original["termination"]);
        assert_eq!(result["sub_agent_progress"], original["sub_agent_progress"]);
        assert_eq!(result["response_truncated"], true);
        assert_eq!(result["response_truncation_hint"], SYNTHETIC_HINT);
        assert!(serialized_size(&result) <= RESULT_MAX_BYTES);
    }
}

fn error_text(error: ToolInvokeError) -> String {
    let ToolInvokeError::Recoverable(message) = error else {
        panic!("expected recoverable metadata overflow");
    };
    assert!(diagnostic_size(&message) <= RESULT_MAX_BYTES);
    assert!(message.contains("Child turn has completed"));
    assert!(message.contains("before retrying"));
    message
}

#[test]
fn metadata_only_overflow_preserves_identity_when_full_diagnostic_fits() {
    for field in ["sub_agent_progress", "termination"] {
        let mut original = completed("");
        original[field] = json!({"title": "\"😀".repeat(40_000)});
        let message = error_text(fit(original, false).unwrap_err());
        assert!(message.contains("session_id: child"));
        assert!(message.contains("session_load(session_id=\"child\")"));
    }
}

#[test]
fn diagnostic_drops_identity_not_a_partial_identity_when_it_cannot_fit() {
    let mut original = completed("answer");
    original["session_id"] = json!("\"\\😀".repeat(40_000));
    let message = error_text(fit(original, false).unwrap_err());
    assert_eq!(message, METADATA_OVERFLOW);
    assert!(!message.contains("session_load"));
    assert!(!message.contains("session_id"));
}

#[test]
fn minimal_identity_preflight_does_not_reject_fitting_identity() {
    assert!(preflight(
        "child",
        json!({"session_id": "child"}),
        "helper",
        "invocation"
    )
    .is_ok());
    let id = "\"\\😀".repeat(40_000);
    let error = preflight(&id, json!({"session_id": id}), "helper", "invocation").unwrap_err();
    let ToolInvokeError::Recoverable(message) = error else {
        panic!("recoverable");
    };
    assert_eq!(message, IDENTITY_OVERFLOW);
    assert!(diagnostic_size(&message) <= RESULT_MAX_BYTES);
    assert!(!message.contains(&id));
}

#[test]
fn both_sync_tool_descriptions_explain_response_recovery_and_completed_errors() {
    for spec in [
        super::super::session_new_spec("helper", None),
        super::super::session_prompt_spec("helper", None),
    ] {
        for contract in [
            "131072",
            "response_truncated",
            "session_load",
            "returned session_id",
            "do not invent a prompt_id",
            "Synthetic termination",
            "before retrying",
        ] {
            assert!(spec.description.contains(contract), "missing {contract}");
        }
    }
}

#[test]
fn diagnostic_budget_reserves_the_engine_partial_result_at_the_boundary() {
    let base = diagnostic_size("");
    let fits = "a".repeat(RESULT_MAX_BYTES - base);
    assert_eq!(diagnostic_size(&fits), RESULT_MAX_BYTES);
    let partial = json!("p".repeat(harnx_toolset::PARTIAL_RESULT_MAX_BYTES - 2));
    let projected = harnx_core::partial_result::output_with_partial_result(
        json!({"is_error": true, "error": fits}),
        Some(&partial),
    );
    assert_eq!(serialized_size(&projected), RESULT_MAX_BYTES);
    assert!(diagnostic_size(&(fits + "a")) > RESULT_MAX_BYTES);
}

#[test]
fn preflight_reserves_mandatory_progress_and_invocation_identity() {
    let old_minimum = json!({
        "session_id": "", "response": "", "sub_agent": {"agent": "helper", "session_id": ""},
        "sub_agent_progress": {"session_id": "", "agent": "helper"},
        "response_truncated": true, "response_truncation_hint": HISTORY_HINT
    });
    // This identity fit the old partial progress skeleton, but cannot fit the
    // real mandatory progress envelope even without optional fields.
    let id = "x".repeat((RESULT_MAX_BYTES - serialized_size(&old_minimum)) / 3);
    assert!(preflight(
        &id,
        json!({"agent": "helper", "session_id": id}),
        "helper",
        "call"
    )
    .is_err());
    assert!(preflight(
        "",
        json!({"agent": "helper", "session_id": ""}),
        "helper",
        &"x".repeat(RESULT_MAX_BYTES)
    )
    .is_err());
}

#[test]
fn metadata_diagnostic_identity_fallback_accounts_for_partial_result_reserve() {
    // Identity would fit in the error by itself, but not with a maximal
    // engine-attached partial result. Never return a clipped identity instead.
    let id = "x".repeat((RESULT_MAX_BYTES - 1000) / 2);
    let identified = format!(
        "{METADATA_OVERFLOW} session_id: {id}. Use session_load(session_id={}).",
        json!(id)
    );
    assert!(serialized_size(&json!({"is_error": true, "error": identified})) <= RESULT_MAX_BYTES);
    assert!(diagnostic_size(&identified) > RESULT_MAX_BYTES);
    let mut original = completed("");
    original["session_id"] = json!(id);
    original["sub_agent"]["session_id"] = json!(id);
    original["sub_agent_progress"]["session_id"] = json!(id);
    assert_eq!(
        error_text(fit(original, false).unwrap_err()),
        METADATA_OVERFLOW
    );
}
