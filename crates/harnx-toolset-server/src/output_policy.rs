//! Operator-set output policies for wrapper tool results.
//!
//! An [`OutputPolicies`] holds a default [`OutputPolicy`] and ordered
//! per-tool overrides. Each override matches the tool name the wrapper
//! exposes with the same glob matcher as `--enable-tool`; the first match
//! wins and fields it leaves unset inherit the default. Parsing here is pure,
//! so hand-written command-line parsers can reuse it through
//! [`OutputPolicyFlags`]; clap-based binaries flatten [`OutputPolicyArgs`].

mod args;
mod flags;
#[cfg(test)]
mod tests;

use globset::{Glob, GlobMatcher};
use std::str::FromStr;

pub use args::OutputPolicyArgs;
pub use flags::OutputPolicyFlags;

use crate::result_limits::{
    check_max_result_bytes, parse_max_result_bytes, DEFAULT_MAX_RESULT_BYTES,
};

/// The format a tool's oversized results usually have.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ResultShape {
    /// Detect the format from the content and any declared MIME type.
    #[default]
    Auto,
    Json,
    Ndjson,
    Markdown,
    /// Plain text: a head/tail preview, never an outline.
    Text,
    /// Opaque data: only the size, MIME type and link, no preview.
    Raw,
}

impl ResultShape {
    const NAMES: [(&'static str, Self); 6] = [
        ("auto", Self::Auto),
        ("json", Self::Json),
        ("ndjson", Self::Ndjson),
        ("markdown", Self::Markdown),
        ("text", Self::Text),
        ("raw", Self::Raw),
    ];

    pub fn name(self) -> &'static str {
        Self::NAMES
            .iter()
            .find(|(_, shape)| *shape == self)
            .map_or("auto", |(name, _)| name)
    }
}

impl FromStr for ResultShape {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        Self::NAMES
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(raw.trim()))
            .map(|(_, shape)| *shape)
            .ok_or_else(|| {
                format!(
                    "unknown result shape {raw:?}; use auto, json, ndjson, markdown, text or raw"
                )
            })
    }
}

/// How one tool's oversized results are bounded and retained.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutputPolicy {
    /// Compact serialized JSON bytes allowed per result.
    pub max_bytes: usize,
    pub shape: ResultShape,
    /// Keep the full original as a session attachment when truncating.
    pub retain: bool,
    /// Prefer a structural outline over a head/tail preview.
    pub outline: bool,
}

impl Default for OutputPolicy {
    fn default() -> Self {
        Self {
            max_bytes: DEFAULT_MAX_RESULT_BYTES,
            shape: ResultShape::Auto,
            retain: true,
            outline: true,
        }
    }
}

/// Policy fields an override sets; unset fields inherit the default policy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PolicyPatch {
    pub max_bytes: Option<usize>,
    pub shape: Option<ResultShape>,
    pub retain: Option<bool>,
    pub outline: Option<bool>,
}

impl PolicyPatch {
    pub fn apply(&self, base: &OutputPolicy) -> OutputPolicy {
        OutputPolicy {
            max_bytes: self.max_bytes.unwrap_or(base.max_bytes),
            shape: self.shape.unwrap_or(base.shape),
            retain: self.retain.unwrap_or(base.retain),
            outline: self.outline.unwrap_or(base.outline),
        }
    }

    fn set(&mut self, key: &str, value: &str) -> Result<(), String> {
        let duplicate = match key {
            "max_bytes" => self
                .max_bytes
                .replace(parse_max_result_bytes(value)?)
                .is_some(),
            "shape" => self.shape.replace(value.parse()?).is_some(),
            "retain" => self.retain.replace(parse_bool(value)?).is_some(),
            "outline" => self.outline.replace(parse_bool(value)?).is_some(),
            _ => {
                return Err(format!(
                    "unknown policy key {key:?}; use max_bytes, shape, retain or outline"
                ))
            }
        };
        match duplicate {
            true => Err(format!("policy key {key:?} is set more than once")),
            false => Ok(()),
        }
    }
}

fn parse_bool(raw: &str) -> Result<bool, String> {
    match raw {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(format!("expected true or false, got {raw:?}")),
    }
}

/// One `<GLOB>=key:value,…` override, e.g. `search_*=shape:json,max_bytes:65536`.
#[derive(Clone, Debug)]
pub struct ToolPolicyOverride {
    pattern: String,
    matcher: GlobMatcher,
    patch: PolicyPatch,
}

impl ToolPolicyOverride {
    pub fn pattern(&self) -> &str {
        &self.pattern
    }

    pub fn patch(&self) -> &PolicyPatch {
        &self.patch
    }

    /// Same matching as `--enable-tool` ([`crate::filter::tool_enabled`]).
    pub fn matches(&self, tool: &str) -> bool {
        self.matcher.is_match(tool)
    }
}

impl FromStr for ToolPolicyOverride {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        let (pattern, settings) = raw
            .split_once('=')
            .ok_or("expected <GLOB>=key:value[,key:value…]")?;
        if pattern.is_empty() {
            return Err("empty glob pattern is not allowed".into());
        }
        let matcher = Glob::new(pattern)
            .map_err(|error| format!("invalid glob pattern {pattern:?}: {error}"))?
            .compile_matcher();
        let mut patch = PolicyPatch::default();
        for setting in settings.split(',') {
            let (key, value) = setting
                .split_once(':')
                .ok_or_else(|| format!("expected key:value, got {setting:?}"))?;
            patch.set(key.trim(), value.trim())?;
        }
        Ok(Self {
            pattern: pattern.to_owned(),
            matcher,
            patch,
        })
    }
}

/// A default policy plus ordered per-tool overrides; the first match wins.
#[derive(Clone, Debug, Default)]
pub struct OutputPolicies {
    default: OutputPolicy,
    overrides: Vec<ToolPolicyOverride>,
}

impl OutputPolicies {
    pub fn new(default: OutputPolicy) -> Self {
        Self {
            default,
            overrides: Vec::new(),
        }
    }

    pub fn builder() -> OutputPoliciesBuilder {
        OutputPoliciesBuilder::default()
    }

    pub fn default_policy(&self) -> &OutputPolicy {
        &self.default
    }

    pub fn overrides(&self) -> &[ToolPolicyOverride] {
        &self.overrides
    }

    /// The effective policy for the tool name the wrapper exposes.
    pub fn for_tool(&self, tool: &str) -> OutputPolicy {
        self.overrides
            .iter()
            .find(|candidate| candidate.matches(tool))
            .map_or(self.default, |found| found.patch.apply(&self.default))
    }

    /// Lower the default and every override's `max_bytes` to at most
    /// `ceiling`, for wrappers whose replies have a hard size limit of their
    /// own. Other settings are unchanged.
    pub fn clamp_max_bytes(mut self, ceiling: usize) -> Self {
        self.default.max_bytes = self.default.max_bytes.min(ceiling);
        for entry in &mut self.overrides {
            entry.patch.max_bytes = entry.patch.max_bytes.map(|bytes| bytes.min(ceiling));
        }
        self
    }

    /// Compact description for diagnostics, e.g.
    /// `max_bytes=131072 shape=auto retain=true outline=true; search_*: shape=json`.
    pub fn describe(&self) -> String {
        let OutputPolicy {
            max_bytes,
            shape,
            retain,
            outline,
        } = self.default;
        let mut text = format!(
            "max_bytes={max_bytes} shape={} retain={retain} outline={outline}",
            shape.name()
        );
        for entry in &self.overrides {
            text.push_str(&format!(
                "; {}: {}",
                entry.pattern,
                describe_patch(&entry.patch)
            ));
        }
        text
    }
}

fn describe_patch(patch: &PolicyPatch) -> String {
    let fields = [
        patch.max_bytes.map(|value| format!("max_bytes={value}")),
        patch.shape.map(|value| format!("shape={}", value.name())),
        patch.retain.map(|value| format!("retain={value}")),
        patch.outline.map(|value| format!("outline={value}")),
    ];
    fields.into_iter().flatten().collect::<Vec<_>>().join(" ")
}

/// Builds [`OutputPolicies`] from individually parsed settings.
#[derive(Clone, Debug, Default)]
pub struct OutputPoliciesBuilder {
    default: PolicyPatch,
    overrides: Vec<ToolPolicyOverride>,
}

impl OutputPoliciesBuilder {
    pub fn max_bytes(mut self, max_bytes: usize) -> Self {
        self.default.max_bytes = Some(max_bytes);
        self
    }

    pub fn shape(mut self, shape: ResultShape) -> Self {
        self.default.shape = Some(shape);
        self
    }

    pub fn retain(mut self, retain: bool) -> Self {
        self.default.retain = Some(retain);
        self
    }

    pub fn outline(mut self, outline: bool) -> Self {
        self.default.outline = Some(outline);
        self
    }

    /// Append an override; earlier overrides take precedence.
    pub fn tool_override(mut self, entry: ToolPolicyOverride) -> Self {
        self.overrides.push(entry);
        self
    }

    /// Validates the default byte cap the same way `--max-result-bytes` does.
    pub fn build(self) -> Result<OutputPolicies, String> {
        self.default
            .max_bytes
            .map(check_max_result_bytes)
            .transpose()?;
        Ok(OutputPolicies {
            default: self.default.apply(&OutputPolicy::default()),
            overrides: self.overrides,
        })
    }
}
