//! Opt-in complete-result budgets checked after native dispatch metadata.
//!
//! This private metadata travels only from a tool implementation to dispatch.
//! It is removed before measuring or delivering the result. Transport and journal
//! resource limits remain independent of this caller-requested success budget.
use rmcp::model::{CallToolResult, MetaObject};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const KEY: &str = "harnx:delivery_budget";

#[derive(Serialize, Deserialize)]
struct DeliveryBudget {
    max_bytes: usize,
    failure: CallToolResult,
}

/// Ask native dispatch to recheck a successful result after adding provenance.
///
/// `failure` must be a bounded tool error preserving any already-executed job's
/// status and recovery references. Errors may exceed tiny success budgets.
/// Direct in-process callers do not run native dispatch's finalization step.
pub fn defer(result: &mut CallToolResult, max_bytes: usize, failure: CallToolResult) {
    let budget = DeliveryBudget { max_bytes, failure };
    let deferred = match serde_json::to_value(&budget) {
        Ok(deferred) => deferred,
        Err(_) => {
            // If a future result type cannot serialize, return the tool's error
            // rather than deliver a success whose budget cannot be checked.
            *result = budget.failure;
            return;
        }
    };
    result
        .meta
        .get_or_insert_with(MetaObject::new)
        .0
        .insert(KEY.to_owned(), deferred);
}

pub(crate) fn enforce(result: &mut Value) {
    let Some(object) = result.as_object_mut() else {
        return;
    };
    let Some(meta) = object.get_mut("_meta").and_then(Value::as_object_mut) else {
        return;
    };
    let Some(deferred) = meta.remove(KEY) else {
        return;
    };
    if meta.is_empty() {
        object.remove("_meta");
    }
    let budget = match serde_json::from_value::<DeliveryBudget>(deferred) {
        Ok(budget) if budget.failure.is_error == Some(true) => budget,
        _ => {
            *result = serde_json::json!({"content":[{"type":"text","text":"invalid deferred result budget"}],"isError":true});
            return;
        }
    };
    if serde_json::to_vec(result).is_ok_and(|bytes| bytes.len() <= budget.max_bytes) {
        return;
    }
    // Preserve attested execution context, not the pre-attestation metadata in
    // the tool's fallback. The error itself is not a successful partial report.
    let meta = result.get("_meta").cloned();
    *result = match serde_json::to_value(budget.failure) {
        Ok(failure) => failure,
        Err(_) => {
            serde_json::json!({"content":[{"type":"text","text":"cannot serialize deferred delivery failure"}],"isError":true})
        }
    };
    if let Some(meta) = meta {
        result["_meta"] = meta;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmcp::model::ContentBlock;
    use serde_json::json;

    fn failure() -> CallToolResult {
        CallToolResult::error(vec![ContentBlock::text(
            "already executed: exec-test; exit_code: 7",
        )])
    }

    #[test]
    fn exact_budget_counts_final_metadata_not_private_instruction() {
        let mut original = CallToolResult::success(vec![ContentBlock::text("é\"\\\n")]);
        original.meta = Some(MetaObject(
            json!({"attested":"server/call"})
                .as_object()
                .unwrap()
                .clone(),
        ));
        let expected = serde_json::to_value(&original).unwrap();
        let cap = serde_json::to_vec(&expected).unwrap().len();
        for (budget, failed) in [(cap, false), (cap - 1, true)] {
            let mut result = original.clone();
            defer(&mut result, budget, failure());
            let mut result = serde_json::to_value(result).unwrap();
            enforce(&mut result);
            assert_eq!(result["isError"] == true, failed, "{result}");
            assert_eq!(result["_meta"], expected["_meta"]);
            if !failed {
                assert_eq!(result, expected);
            }
        }
    }

    #[test]
    fn private_only_metadata_is_removed_before_sizing() {
        let mut result = CallToolResult::success(vec![]);
        let expected = serde_json::to_value(&result).unwrap();
        defer(
            &mut result,
            serde_json::to_vec(&expected).unwrap().len(),
            failure(),
        );
        let mut result = serde_json::to_value(result).unwrap();
        enforce(&mut result);
        assert_eq!(result, expected);
    }

    #[test]
    fn unrequested_budget_does_not_change_result() {
        for original in [json!({"_meta":{}}), json!({"content":[]}), json!(null)] {
            let mut result = original.clone();
            enforce(&mut result);
            assert_eq!(result, original);
        }
    }

    #[test]
    fn malformed_budget_fails_closed() {
        let mut result = json!({"_meta":{KEY:{"max_bytes":"wrong"}},"content":[]});
        enforce(&mut result);
        assert_eq!(result["isError"], true);
        assert!(result.get("_meta").is_none());
    }
}
