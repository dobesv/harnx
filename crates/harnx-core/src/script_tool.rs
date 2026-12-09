//! User-defined tools backed by in-process BashKit or Monty Python scripts.

use crate::json_schema::JsonSchema;
use harnx_toolset::ScriptOutput;
use serde::de::{Deserializer, Error as _};
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Portable tool-name limit, including providers with a 64-character maximum.
pub const MAX_SCRIPT_TOOL_NAME_LEN: usize = 64;

const DEFAULT_SCRIPT_TOOL_TIMEOUT_SECS: u64 = 300;

/// Serialized definition shared by global config and one-definition package files.
/// Schema compilation and cross-source checks belong to the runtime loader.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ScriptToolDefinition {
    pub name: String,
    pub description: String,
    pub parameters: JsonSchema,
    /// Literal names, globs or toolsets; empty permits no inner calls.
    pub tools: Vec<String>,
    #[serde(flatten)]
    pub source: ScriptToolSource,
    #[serde(serialize_with = "serialize_timeout")]
    pub timeout: Duration,
    pub output: ScriptToolOutput,
    /// JSON Schema of what a script caller reads: the printed value for
    /// `output: json`, the envelope's `structuredContent` for `output: mcp`.
    /// Declared for `help <tool>`; results are not checked against it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<serde_json::Value>,
    /// Which result field a `bash` script command prints on stdout and
    /// stderr and uses as its exit status, as a native tool's mapping does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script_output: Option<ScriptOutput>,
    /// MiniJinja template for the call's display text; context is `args`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_template: Option<String>,
    /// MiniJinja template for the result's display text; context is `result`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_template: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum ScriptToolSource {
    Bash { bash: String },
    Python { python: String },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ScriptToolOutput {
    #[default]
    Text,
    /// stdout is one JSON value, which is the result as it is.
    Json,
    /// stdout is an MCP tool result: a `content` array for the model and an
    /// optional `structuredContent` object for script callers.
    Mcp,
}

impl ScriptToolOutput {
    /// Whether a script caller gets a structured value it can describe and map.
    pub fn is_structured(self) -> bool {
        !matches!(self, Self::Text)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawScriptToolDefinition {
    name: String,
    description: String,
    parameters: JsonSchema,
    #[serde(default)]
    tools: Vec<String>,
    bash: Option<String>,
    python: Option<String>,
    timeout: Option<String>,
    #[serde(default)]
    output: ScriptToolOutput,
    output_schema: Option<serde_json::Value>,
    script_output: Option<serde_json::Value>,
    call_template: Option<String>,
    result_template: Option<String>,
}

impl<'de> Deserialize<'de> for ScriptToolDefinition {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // Keep names in field errors, including errors from deny_unknown_fields.
        let value = serde_json::Value::deserialize(deserializer)?;
        let name = value
            .get("name")
            .and_then(|name| name.as_str())
            .unwrap_or("<unnamed>");
        parse_definition(&value)
            .map_err(|error| D::Error::custom(format!("script tool '{name}': {error}")))
    }
}

fn parse_definition(value: &serde_json::Value) -> Result<ScriptToolDefinition, String> {
    let raw: RawScriptToolDefinition =
        serde_json::from_value(value.clone()).map_err(|error| error.to_string())?;
    crate::middleware::validate_entry_shape(value, &raw.name)?;
    validate_script_tool_name(&raw.name)?;
    validate_result_declarations(&raw)?;
    let source = match (raw.bash, raw.python) {
        (Some(bash), None) => ScriptToolSource::Bash { bash },
        (None, Some(python)) => ScriptToolSource::Python { python },
        _ => return Err("requires exactly one of bash or python".into()),
    };
    let timeout =
        crate::middleware::parse_entry_timeout(raw.timeout, DEFAULT_SCRIPT_TOOL_TIMEOUT_SECS)?;
    let output_schema = raw.output_schema;
    if output_schema
        .as_ref()
        .is_some_and(|schema| !schema.is_object())
    {
        return Err("output_schema must be a JSON Schema object".into());
    }
    let script_output = raw.script_output.map(parse_script_output).transpose()?;
    validate_template("call_template", raw.call_template.as_deref())?;
    validate_template("result_template", raw.result_template.as_deref())?;
    Ok(ScriptToolDefinition {
        name: raw.name,
        description: raw.description,
        parameters: raw.parameters,
        tools: raw.tools,
        source,
        timeout,
        output: raw.output,
        output_schema,
        script_output,
        call_template: raw.call_template,
        result_template: raw.result_template,
    })
}

/// Templates compile at load so a typo is an error naming the key, not a
/// log line at render time that silently falls back to the raw display.
fn validate_template(key: &str, template: Option<&str>) -> Result<(), String> {
    let Some(template) = template else {
        return Ok(());
    };
    crate::tool::validate_tool_template(template).map_err(|error| format!("{key}: {error}"))
}

/// A text result has no fields to describe or map.
fn validate_result_declarations(raw: &RawScriptToolDefinition) -> Result<(), String> {
    if raw.output.is_structured() {
        return Ok(());
    }
    match (&raw.output_schema, &raw.script_output) {
        (None, None) => Ok(()),
        (Some(_), _) => Err("output_schema requires output: json or output: mcp".into()),
        (None, Some(_)) => Err("script_output requires output: json or output: mcp".into()),
    }
}

/// `ScriptOutput` tolerates unknown keys, since a tool server may be newer
/// than the worker reading its mapping. A local definition is strict, so a
/// misspelled key fails at load instead of printing the whole object.
fn parse_script_output(value: serde_json::Value) -> Result<ScriptOutput, String> {
    let output: ScriptOutput =
        serde_json::from_value(value.clone()).map_err(|error| format!("script_output: {error}"))?;
    let known = serde_json::to_value(&output).map_err(|error| error.to_string())?;
    let dropped = value
        .as_object()
        .into_iter()
        .flatten()
        .find(|(key, _)| known.get(key.as_str()).is_none());
    match dropped {
        Some((key, serde_json::Value::Null)) => {
            Err(format!("script_output: {key} must not be null"))
        }
        Some((key, _)) => Err(format!("script_output: unknown field `{key}`")),
        None => Ok(output),
    }
}

/// Validate without sanitizing: changing a declared name could hide a collision.
pub fn validate_script_tool_name(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name.len() > MAX_SCRIPT_TOOL_NAME_LEN
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        return Err(format!(
            "name must contain 1-{MAX_SCRIPT_TOOL_NAME_LEN} characters from [A-Za-z0-9_-]"
        ));
    }
    Ok(())
}

fn serialize_timeout<S: serde::Serializer>(
    duration: &Duration,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&humantime::format_duration(*duration).to_string())
}

#[cfg(test)]
mod tests;
