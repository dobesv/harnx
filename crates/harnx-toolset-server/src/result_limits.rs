//! Per-result presentation limits driven by [`OutputPolicies`]. Stored
//! originals are never truncated.
//!
//! A result within the tool's `max_bytes` passes unchanged. Otherwise each
//! oversized content part becomes a bounded preview, and anything that still
//! can't fit becomes one text summary of the whole result. With a trusted
//! session, storage and `retain`, originals are kept as session attachments and
//! previews point at them; without any of those, or when storage fails, the
//! preview says the original was not retained. Truncation never marks a
//! successful result as an error, and an upstream `isError` is kept.

mod aggregate;
mod excerpt;
mod parts;
mod presentation;
mod preview;
mod storage;
mod text;

use async_nats::jetstream;
use harnx_core::cid_url::SessionRef;
use harnx_toolset::ToolInvokeError;
use serde_json::{json, Value};

use crate::output_policy::{OutputPolicies, OutputPolicy};
pub use excerpt::TextExcerpt;
use parts::{may_replace, replace_part};
pub use presentation::{recovery_hint, result_limit_notice, text_mime, FitJob};
use storage::{Retention, Storage};

pub const DEFAULT_MAX_RESULT_BYTES: usize = harnx_core::safety::DEFAULT_MAX_BYTES;
/// Room for a notice, attachment reference and retrieval instructions.
pub const MIN_MAX_RESULT_BYTES: usize = 1024;

pub fn parse_max_result_bytes(raw: &str) -> Result<usize, String> {
    let value = raw
        .parse::<usize>()
        .map_err(|_| "expected a positive byte count".to_string())?;
    check_max_result_bytes(value)
}

pub fn check_max_result_bytes(value: usize) -> Result<usize, String> {
    match value >= MIN_MAX_RESULT_BYTES {
        true => Ok(value),
        false => Err(format!(
            "must be at least {MIN_MAX_RESULT_BYTES} serialized bytes"
        )),
    }
}

/// Applies [`OutputPolicies`] to MCP `CallToolResult` JSON. Reuses the serving
/// connection; callers without attested ownership cannot retain originals.
#[derive(Default)]
pub struct ResultLimits {
    policies: OutputPolicies,
    storage: Option<Storage>,
}

impl ResultLimits {
    /// The default policy with a different byte cap.
    pub fn new(max_bytes: usize) -> anyhow::Result<Self> {
        let policies = OutputPolicies::builder()
            .max_bytes(max_bytes)
            .build()
            .map_err(|error| anyhow::anyhow!("max-result-bytes {error}"))?;
        Ok(Self::from_policies(policies))
    }

    pub fn from_policies(policies: OutputPolicies) -> Self {
        Self {
            policies,
            storage: None,
        }
    }

    pub fn with_storage(mut self, jetstream: jetstream::Context, replicas: usize) -> Self {
        self.storage = Some(Storage::new(jetstream, replicas));
        self
    }

    pub fn policies(&self) -> &OutputPolicies {
        &self.policies
    }

    /// Bound `original` with the default policy, ignoring per-tool overrides.
    pub async fn normalize(
        &self,
        original: Value,
        session: Option<&SessionRef>,
    ) -> Result<Value, ToolInvokeError> {
        let policy = *self.policies.default_policy();
        Ok(self.apply(policy, original, session).await)
    }

    /// Bound `original` with the policy for `tool`, the name the wrapper exposes.
    pub async fn normalize_tool(
        &self,
        tool: &str,
        original: Value,
        session: Option<&SessionRef>,
    ) -> Result<Value, ToolInvokeError> {
        let policy = self.policies.for_tool(tool);
        Ok(self.apply(policy, original, session).await)
    }

    async fn apply(
        &self,
        policy: OutputPolicy,
        original: Value,
        session: Option<&SessionRef>,
    ) -> Value {
        let size = serialized_len(&original);
        if size <= policy.max_bytes {
            return original;
        }
        let retention = self.retention(policy, session).await;
        Normalization {
            original: &original,
            size,
            policy,
            retention: retention.as_ref(),
        }
        .run()
        .await
    }

    /// Upload capability when `policy` retains and a session and storage exist.
    async fn retention<'a>(
        &'a self,
        policy: OutputPolicy,
        session: Option<&'a SessionRef>,
    ) -> Option<Retention<'a>> {
        match (policy.retain, session, &self.storage) {
            (true, Some(session), Some(storage)) => storage.retention(session).await,
            _ => None,
        }
    }
}

/// One oversized result and what can be done with it.
struct Normalization<'a> {
    original: &'a Value,
    /// Compact serialized size of `original`.
    size: usize,
    policy: OutputPolicy,
    retention: Option<&'a Retention<'a>>,
}

impl Normalization<'_> {
    async fn run(&self) -> Value {
        let Some(plan) = PartPlan::new(self.original, self.policy.max_bytes) else {
            return self.aggregate().await;
        };
        match self.replace_parts(plan).await {
            Some(result) if serialized_len(&result) <= self.policy.max_bytes => result,
            // Escaping, metadata, commas and all envelope fields count toward the cap.
            _ => self.aggregate().await,
        }
    }

    async fn replace_parts(&self, plan: PartPlan) -> Option<Value> {
        // Check every part before uploading any: one only the aggregate
        // summary can represent would leave earlier parts' copies orphaned.
        let content = &self.original["content"];
        if !plan
            .indices
            .iter()
            .all(|&index| may_replace(&content[index], plan.budget, self))
        {
            return None;
        }
        let mut result = self.original.clone();
        for index in plan.indices {
            let replacement = replace_part(&result["content"][index], plan.budget, self).await?;
            result["content"][index] = replacement;
        }
        Some(result)
    }
}

struct PartPlan {
    indices: Vec<usize>,
    budget: usize,
}

impl PartPlan {
    /// `None` when the whole result needs the aggregate summary.
    fn new(original: &Value, max_bytes: usize) -> Option<Self> {
        let parts = original.get("content").and_then(Value::as_array)?;
        // Only parts that cannot fit alone in a minimal result are oversized.
        // Many individually fitting parts use the aggregate summary.
        let indices: Vec<usize> = parts
            .iter()
            .enumerate()
            .filter(|(_, part)| serialized_len(&json!({"content": [part]})) > max_bytes)
            .map(|(index, _)| index)
            .collect();
        if indices.is_empty() {
            return None;
        }
        let mut skeleton = original.clone();
        for &index in &indices {
            skeleton["content"][index] = Value::Null;
        }
        let base_bytes = serialized_len(&skeleton).saturating_sub(4 * indices.len());
        let available = max_bytes.checked_sub(base_bytes)?;
        Some(Self {
            budget: available / indices.len(),
            indices,
        })
    }
}

fn serialized_len(value: &Value) -> usize {
    // Values received from serde_json cannot fail serialization.
    serde_json::to_vec(value)
        .expect("serialize JSON Value")
        .len()
}
