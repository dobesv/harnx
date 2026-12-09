//! Shared clap flags for clap-based MCP wrappers; flatten into a binary's args.

use super::{OutputPolicies, OutputPolicy, ResultShape, ToolPolicyOverride};
use crate::result_limits::{parse_max_result_bytes, DEFAULT_MAX_RESULT_BYTES};

/// Output policy flags. The command line wins over `HARNX_MCP_MAX_RESULT_BYTES`.
#[derive(clap::Args, Clone, Debug)]
pub struct OutputPolicyArgs {
    /// Maximum compact serialized JSON bytes per tool result (not per round).
    #[arg(long, env = "HARNX_MCP_MAX_RESULT_BYTES", default_value_t = DEFAULT_MAX_RESULT_BYTES, value_parser = parse_max_result_bytes)]
    pub max_result_bytes: usize,

    /// Usual shape of oversized results: auto, json, ndjson, markdown, text or raw.
    #[arg(long, value_name = "SHAPE", default_value = "auto", value_parser = clap::builder::ValueParser::new(str::parse::<ResultShape>))]
    pub result_shape: ResultShape,

    /// Don't keep oversized originals as session attachments.
    #[arg(long)]
    pub no_retain_result: bool,

    /// Use head/tail previews instead of structural outlines.
    #[arg(long)]
    pub no_result_outline: bool,

    /// Per-tool override `<GLOB>=key:value,…` with keys max_bytes, shape,
    /// retain and outline (repeatable; the first matching glob wins).
    #[arg(long = "tool-result-policy", value_name = "GLOB=KEY:VALUE,...", action = clap::ArgAction::Append, value_parser = clap::builder::ValueParser::new(str::parse::<ToolPolicyOverride>))]
    pub tool_result_policy: Vec<ToolPolicyOverride>,
}

impl OutputPolicyArgs {
    /// The value parsers already validated every field.
    pub fn policies(&self) -> OutputPolicies {
        OutputPolicies {
            default: OutputPolicy {
                max_bytes: self.max_result_bytes,
                shape: self.result_shape,
                retain: !self.no_retain_result,
                outline: !self.no_result_outline,
            },
            overrides: self.tool_result_policy.clone(),
        }
    }
}
