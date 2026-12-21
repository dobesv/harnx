//! Tool-declared coalescing rule carried in `ToolSpec.meta["harnx:coalesce"]`.
//!
//! A tool that is often called several times in a row (a polling wait, a
//! status check) declares which of its arguments identify "the same" call.
//! Clients fold consecutive calls with the same key into one row. The rule only
//! names arguments; `harnx_core::tool::coalesce_key` turns a rule and a call's
//! arguments into the opaque key clients compare.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// `_meta` key holding a tool's [`CoalesceRule`].
pub const COALESCE_META_KEY: &str = "harnx:coalesce";

/// Argument names with this prefix are runtime-injected, never model-supplied,
/// so they can't identify a call.
const RESERVED_ARG_PREFIX: &str = "__harnx_";

/// Which arguments make two calls of a tool "the same" for display folding.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CoalesceRule {
    /// Top-level argument names whose values form the key, in order. An empty
    /// list folds every consecutive call of the tool together.
    pub key_args: Vec<String>,
    /// Replaces the tool name in the key so different tools can share runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
}

impl CoalesceRule {
    /// A rule keyed on the given argument names.
    pub fn new<I, S>(key_args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            key_args: key_args.into_iter().map(Into::into).collect(),
            group: None,
        }
    }

    /// Let calls of different tools that share `group` fold together.
    // qual:api reason: "Builder for toolset authors in other crates; no v1 tool sets a group."
    #[must_use]
    pub fn with_group(mut self, group: impl Into<String>) -> Self {
        self.group = Some(group.into());
        self
    }
}

/// Decode and validate a `_meta` value.
///
/// Errors name the problem but never echo the value or an unknown field's
/// name, which come from a possibly untrusted tool server. That's why this
/// checks fields by hand instead of reporting serde's errors.
pub fn parse_coalesce_rule(value: &Value) -> Result<CoalesceRule, String> {
    let Value::Object(map) = value else {
        return Err("expected an object".to_string());
    };
    if map.keys().any(|key| key != "key_args" && key != "group") {
        return Err("unknown field; expected only `key_args` and `group`".to_string());
    }
    let key_args = match map.get("key_args") {
        None => return Err("`key_args` is missing".to_string()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| match item {
                Value::String(name) => Ok(name.clone()),
                _ => Err("`key_args` must be an array of strings".to_string()),
            })
            .collect::<Result<Vec<_>, _>>()?,
        Some(_) => return Err("`key_args` must be an array of strings".to_string()),
    };
    if key_args.iter().any(|name| name.trim().is_empty()) {
        return Err("`key_args` must not hold blank names".to_string());
    }
    if key_args
        .iter()
        .any(|name| name.starts_with(RESERVED_ARG_PREFIX))
    {
        return Err(format!(
            "`key_args` must not name `{RESERVED_ARG_PREFIX}*` arguments"
        ));
    }
    let group = match map.get("group") {
        None | Some(Value::Null) => None,
        Some(Value::String(group)) if !group.trim().is_empty() => Some(group.clone()),
        Some(_) => return Err("`group` must be a non-blank string".to_string()),
    };
    Ok(CoalesceRule { key_args, group })
}
