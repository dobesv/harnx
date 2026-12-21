//! Pure YAML-loaded configuration data.
//!
//! `ConfigData` owns the scalar payload of `config.yaml`. It is fully
//! serde-deserializable and has no runtime state, handles, or closures.
//! The `harnx` crate's `Config` type wraps `ConfigData` and adds runtime
//! fields (clients, session, agent, rag, …).

use std::collections::HashMap;

use indexmap::IndexMap;
use serde::{Deserialize, Deserializer, Serialize};

use crate::agent_config::{deserialize_use_tools, normalize_toolset_value, ToolsetValue};
use crate::hooks::HooksConfig;

fn deserialize_toolsets<'de, D>(
    deserializer: D,
) -> std::result::Result<IndexMap<String, Vec<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    let values = IndexMap::<String, ToolsetValue>::deserialize(deserializer)?;
    Ok(values
        .into_iter()
        .map(|(key, value)| (key, normalize_toolset_value(value)))
        .collect())
}

fn default_terminal_status() -> bool {
    true
}

/// Loop-protection switches from `config.yaml`. Each guard defaults to on.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct LoopDetectionConfig {
    /// Warn about, refuse, and finally stop repeated identical tool calls.
    pub tool_calls: bool,
    /// Stop, retry and finally end a response, streamed or not, whose answer
    /// or thinking keeps repeating the same text.
    pub output: bool,
    /// After a compaction, list the large tool results it removed, return a
    /// result the model was already sent again as a pointer to the earlier
    /// one, and end a turn that keeps asking only for such results.
    pub repeated_results: bool,
}

impl Default for LoopDetectionConfig {
    fn default() -> Self {
        Self {
            tool_calls: true,
            output: true,
            repeated_results: true,
        }
    }
}

impl LoopDetectionConfig {
    /// Apply an agent's front-matter override; unset fields keep the global value.
    pub fn resolve(self, agent: Option<&LoopDetectionOverride>) -> Self {
        let Some(agent) = agent else { return self };
        Self {
            tool_calls: agent.tool_calls.unwrap_or(self.tool_calls),
            output: agent.output.unwrap_or(self.output),
            repeated_results: agent.repeated_results.unwrap_or(self.repeated_results),
        }
    }
}

/// Per-agent override of [`LoopDetectionConfig`], for agents whose job is
/// polling or whose output legitimately repeats.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct LoopDetectionOverride {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repeated_results: Option<bool>,
}

// =============================================================================
// Run Limits Configuration
// =============================================================================

/// User-chosen finite fallback when no positive run timeout is configured.
pub const DEFAULT_RUN_TIMEOUT_SECS: u64 = 86_400;

/// Wall-clock limits for autonomous runs. Only a fresh external admission can
/// start a new deadline; local overrides never extend a frozen ancestor.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct RunLimitsConfig {
    /// Positive seconds override the fallback; omitted/null/nonpositive inherit.
    #[serde(skip_serializing_if = "RunLimitsTimeout::is_omit")]
    pub timeout_secs: RunLimitsTimeout,
}

impl RunLimitsConfig {
    /// Target -> global -> 24-hour fallback. Resolution always returns finite seconds.
    pub fn resolve(self, agent_override: Option<&RunLimitsTimeout>) -> ResolvedRunLimits {
        let seconds = agent_override
            .and_then(RunLimitsTimeout::as_finite_secs)
            .or_else(|| self.timeout_secs.as_finite_secs())
            .unwrap_or(DEFAULT_RUN_TIMEOUT_SECS);
        ResolvedRunLimits {
            timeout_secs: std::num::NonZeroU64::new(seconds).expect("finite policy is positive"),
        }
    }
}

/// Raw numeric policy: inherit or an explicit positive allowance, never a disable switch.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RunLimitsTimeout {
    /// Omitted, null, zero, or negative: use the next configuration level.
    #[default]
    Omit,
    Finite(std::num::NonZeroU64),
}

impl<'de> Deserialize<'de> for RunLimitsTimeout {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let value = serde_json::Value::deserialize(deserializer)?;
        match value {
            serde_json::Value::Null => Ok(Self::Omit),
            serde_json::Value::Number(n) if n.as_i64().is_some_and(|n| n <= 0) => Ok(Self::Omit),
            serde_json::Value::Number(n) => {
                let seconds = n
                    .as_u64()
                    .ok_or_else(|| D::Error::custom("timeout_secs must be an integer or null"))?;
                let signed = i64::try_from(seconds)
                    .map_err(|_| D::Error::custom("timeout_secs is too large"))?;
                if chrono::Duration::try_seconds(signed).is_none() {
                    return Err(D::Error::custom("timeout_secs is too large"));
                }
                Ok(Self::Finite(
                    std::num::NonZeroU64::new(seconds).expect("positive integer"),
                ))
            }
            _ => Err(D::Error::custom("timeout_secs must be an integer or null")),
        }
    }
}

impl Serialize for RunLimitsTimeout {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Omit => serializer.serialize_none(),
            Self::Finite(seconds) => serializer.serialize_u64(seconds.get()),
        }
    }
}

impl RunLimitsTimeout {
    pub fn is_omit(&self) -> bool {
        matches!(self, Self::Omit)
    }

    pub fn as_finite_secs(&self) -> Option<u64> {
        match self {
            Self::Finite(seconds) => Some(seconds.get()),
            Self::Omit => None,
        }
    }
}

/// Normalize delegation overrides with the same numeric rules as config/front matter.
pub fn deserialize_timeout_override<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<u64>, D::Error> {
    RunLimitsTimeout::deserialize(deserializer).map(|timeout| timeout.as_finite_secs())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ResolvedRunLimits {
    pub timeout_secs: std::num::NonZeroU64,
}

/// Per-target finite allowance. Nonpositive values inherit the global policy.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct RunLimitsOverride {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<RunLimitsTimeout>,
}

/// Default wait for a worker to claim an activated NATS session.
pub const DEFAULT_NATS_LEASE_ACQUISITION_TIMEOUT_SECS: u64 = 60;

fn default_nats_lease_acquisition_timeout_secs() -> u64 {
    DEFAULT_NATS_LEASE_ACQUISITION_TIMEOUT_SECS
}

fn deserialize_positive_u64<'de, D>(deserializer: D) -> std::result::Result<u64, D::Error>
where
    D: Deserializer<'de>,
{
    let value = u64::deserialize(deserializer)?;
    if value == 0 {
        return Err(serde::de::Error::custom("value must be greater than zero"));
    }
    Ok(value)
}

/// Scalar YAML-deserialized fields from `config.yaml`.
///
/// This is the pure-data half of `harnx::Config`. It has no runtime state.
#[derive(Deserialize, Clone, Debug)]
#[serde(default)]
pub struct ConfigData {
    #[serde(rename(serialize = "model", deserialize = "model"))]
    #[serde(default)]
    pub model_id: String,
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,

    pub dry_run: bool,
    pub stream: bool,
    pub save: bool,
    pub keybindings: String,
    pub editor: Option<String>,
    pub wrap: Option<String>,
    pub wrap_code: bool,

    pub tool_use: bool,
    #[serde(default)]
    #[serde(alias = "mapping_tools")]
    #[serde(deserialize_with = "deserialize_toolsets")]
    pub toolsets: IndexMap<String, Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_use_tools")]
    pub use_tools: Option<Vec<String>>,

    #[serde(
        default = "default_nats_lease_acquisition_timeout_secs",
        deserialize_with = "deserialize_positive_u64"
    )]
    pub nats_lease_acquisition_timeout_secs: u64,
    pub cleanup_remote_sessions_days: Option<u64>,
    pub compress_threshold: usize,
    /// Compactions a session may do since its last outside input before the
    /// turn stops with a `compaction_limit` termination. `0` means no limit.
    pub max_compactions_without_input: usize,

    pub rag_embedding_model: Option<String>,
    pub rag_reranker_model: Option<String>,
    pub rag_top_k: usize,
    pub rag_chunk_size: Option<usize>,
    pub rag_chunk_overlap: Option<usize>,
    pub rag_template: Option<String>,

    #[serde(default)]
    pub document_loaders: HashMap<String, String>,

    pub highlight: bool,
    pub theme: Option<String>,

    pub show_sequence_numbers: bool,
    pub show_timestamps: bool,

    pub serve_addr: Option<String>,
    /// The URL a browser uses to reach harnx-serve's Web UI, such as
    /// `https://harnx.example.com`. Unset, it is inferred from each request.
    pub serve_public_url: Option<String>,
    /// Root URL of the separate origin that serves attachment previews, such
    /// as `https://harnx-files.example/`. Unset, previews stay on the Web
    /// UI's origin. Needs `serve_public_url` and a signing secret.
    pub serve_attachment_base: Option<String>,
    /// Address the attachment origin listens on (default `127.0.0.1:8001`).
    /// Only valid together with `serve_attachment_base`.
    pub serve_attachment_addr: Option<String>,
    /// Ordered header/cookie sources for the identity recorded on new HTTP sessions.
    pub serve_user_id_sources: Vec<String>,
    /// Trusted group header specs: header:NAME (or NAME) is opaque;
    /// header-csv:NAME parses quoted comma lists. Empty by default.
    pub serve_group_headers: Vec<String>,
    /// Trusted role header specs, with the same syntax as serve_group_headers.
    pub serve_role_headers: Vec<String>,
    /// Default identity for newly created sessions, unless their cluster or caller supplies one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    pub user_agent: Option<String>,
    pub save_shell_history: bool,
    pub sync_models_url: Option<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    // Boxed for the same reason as `AgentConfig::hooks`: `ConfigData` lives
    // inline in `Config`, which every turn dispatch future copies by value.
    pub hooks: Option<Box<HooksConfig>>,

    #[serde(
        default,
        skip_serializing_if = "crate::middleware::MiddlewareConfig::is_empty"
    )]
    pub middleware: crate::middleware::MiddlewareConfig,

    /// Agent-facing tools backed by in-process scripts. Package definitions are
    /// kept in the runtime's resolved catalog, not merged into this source data.
    #[serde(default)]
    pub script_tools: Vec<crate::script_tool::ScriptToolDefinition>,

    /// Enable terminal/OS agent protocol emission. When false, the emitter
    /// suppresses all terminal-agent protocol output. Defaults to true.
    #[serde(default = "default_terminal_status")]
    pub terminal_status: bool,

    /// Loop protection; see [`LoopDetectionConfig`].
    pub loop_detection: LoopDetectionConfig,

    /// Run execution limits; see [`RunLimitsConfig`].
    /// Opt-in: defaults to `Omit` (no limit unless configured).
    #[serde(default)]
    pub run_limits: RunLimitsConfig,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_agent: Option<String>,
    /// Tokens of context growth after which a running tool loop regenerates
    /// the title. Final replies and compaction regenerate it regardless;
    /// 0 disables all title generation.
    pub title_update_threshold: usize,
}

impl ConfigData {
    pub fn validate(&self) -> Result<(), String> {
        if self.nats_lease_acquisition_timeout_secs == 0 {
            return Err(
                "nats_lease_acquisition_timeout_secs must be greater than zero".to_string(),
            );
        }
        Ok(())
    }
}
impl Default for ConfigData {
    // qual:allow(complexity, max_function_lines=64) reason: "Keep exhaustive config field defaults together; this initializer has no control flow."
    fn default() -> Self {
        Self {
            model_id: Default::default(),
            temperature: None,
            top_p: None,

            dry_run: false,
            stream: true,
            save: false,
            keybindings: "emacs".into(),
            editor: None,
            wrap: None,
            wrap_code: false,

            tool_use: true,
            toolsets: Default::default(),
            use_tools: None,

            nats_lease_acquisition_timeout_secs: default_nats_lease_acquisition_timeout_secs(),
            cleanup_remote_sessions_days: None,
            compress_threshold: 150000,
            max_compactions_without_input: 0,

            rag_embedding_model: None,
            rag_reranker_model: None,
            rag_top_k: 5,
            rag_chunk_size: None,
            rag_chunk_overlap: None,
            rag_template: None,

            document_loaders: Default::default(),

            highlight: true,
            theme: None,

            show_sequence_numbers: false,
            show_timestamps: false,

            serve_addr: None,
            serve_public_url: None,
            serve_attachment_base: None,
            serve_attachment_addr: None,
            serve_user_id_sources: Vec::new(),
            serve_group_headers: Vec::new(),
            serve_role_headers: Vec::new(),
            user_id: None,
            user_agent: None,
            save_shell_history: true,
            sync_models_url: None,

            hooks: None,
            middleware: Default::default(),
            script_tools: Vec::new(),

            terminal_status: default_terminal_status(),

            loop_detection: LoopDetectionConfig::default(),

            run_limits: RunLimitsConfig::default(),

            title_agent: None,
            title_update_threshold: 50_000,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serve_membership_headers_default_to_no_trusted_names() {
        for data in [ConfigData::default(), serde_yaml::from_str("{}").unwrap()] {
            assert!(data.serve_group_headers.is_empty());
            assert!(data.serve_role_headers.is_empty());
        }
    }

    #[test]
    fn serve_membership_headers_yaml_keeps_names_and_categories_separate() {
        let data: ConfigData = serde_yaml::from_str(
            "serve_group_headers: [X-Groups, x-other-groups]\nserve_role_headers: [x-roles]\nserve_user_id_sources: [cookie:owner]\n",
        ).unwrap();
        assert_eq!(data.serve_group_headers, ["X-Groups", "x-other-groups"]);
        assert_eq!(data.serve_role_headers, ["x-roles"]);
        assert_eq!(data.serve_user_id_sources, ["cookie:owner"]);
    }

    #[test]
    fn default_matches_historical_values() {
        // Guard against silent drift from the field-level defaults that
        // existed on `harnx::Config::default()` before the split.
        let d = ConfigData::default();
        assert_eq!(d.keybindings, "emacs");
        assert!(d.stream);
        assert!(!d.save);
        assert!(d.tool_use);
        assert!(d.highlight);
        assert!(d.save_shell_history);
        assert_eq!(d.compress_threshold, 150_000);
        assert_eq!(d.rag_top_k, 5);
    }

    #[test]
    fn lease_acquisition_timeout_defaults_to_sixty_seconds() {
        let default = ConfigData::default();
        let from_empty_yaml: ConfigData = serde_yaml::from_str("{}").unwrap();

        assert_eq!(default.nats_lease_acquisition_timeout_secs, 60);
        assert_eq!(from_empty_yaml.nats_lease_acquisition_timeout_secs, 60);
    }

    #[test]
    fn lease_acquisition_timeout_accepts_positive_override() {
        let data: ConfigData =
            serde_yaml::from_str("nats_lease_acquisition_timeout_secs: 17\n").unwrap();

        assert_eq!(data.nats_lease_acquisition_timeout_secs, 17);
        data.validate().unwrap();
    }

    #[test]
    fn lease_acquisition_timeout_rejects_zero() {
        let error = serde_yaml::from_str::<ConfigData>("nats_lease_acquisition_timeout_secs: 0\n")
            .unwrap_err();
        assert!(error.to_string().contains("greater than zero"));

        let data = ConfigData {
            nats_lease_acquisition_timeout_secs: 0,
            ..Default::default()
        };
        assert!(data.validate().unwrap_err().contains("greater than zero"));
    }

    #[test]
    fn empty_yaml_deserializes_to_defaults() {
        // `#[serde(default)]` on the struct + on the individual fields means
        // an empty YAML document must round-trip through Default.
        let got: ConfigData = serde_yaml::from_str("{}").unwrap();
        let default = ConfigData::default();
        assert_eq!(got.keybindings, default.keybindings);
        assert_eq!(got.stream, default.stream);
        assert_eq!(got.tool_use, default.tool_use);
        assert_eq!(got.compress_threshold, default.compress_threshold);
        assert_eq!(got.max_compactions_without_input, 0);
        assert_eq!(got.rag_top_k, default.rag_top_k);
        assert_eq!(got.highlight, default.highlight);
    }

    #[test]
    fn golden_yaml_populates_expected_fields() {
        let yaml = r#"
model: claude-sonnet-4-6
temperature: 0.7
stream: false
save: true
keybindings: vi
compress_threshold: 100000
max_compactions_without_input: 7
rag_top_k: 3
highlight: false
hooks:
  max_resume: 2
"#;
        let got: ConfigData = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(got.model_id, "claude-sonnet-4-6");
        assert_eq!(got.temperature, Some(0.7));
        assert!(!got.stream);
        assert!(got.save);
        assert_eq!(got.keybindings, "vi");
        assert_eq!(got.compress_threshold, 100_000);
        assert_eq!(got.max_compactions_without_input, 7);
        assert_eq!(got.rag_top_k, 3);
        assert!(!got.highlight);
        assert!(got.hooks.is_some());
    }

    #[test]
    fn mapping_tools_alias_for_toolsets() {
        let yaml = "mapping_tools:\n  demo: [fs_read, fs_write]\n";
        let got: ConfigData = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(
            got.toolsets.get("demo"),
            Some(&vec!["fs_read".to_string(), "fs_write".to_string()])
        );
    }

    #[test]
    fn empty_yaml_has_default_title_update_threshold() {
        // Empty YAML must deserialize to the default 50000
        let got: ConfigData = serde_yaml::from_str("{}").unwrap();
        assert_eq!(got.title_update_threshold, 50_000);
        assert!(got.title_agent.is_none());
    }

    #[test]
    fn title_agent_and_threshold_roundtrip() {
        let yaml = r#"
title_agent: claude-sonnet-4-6
title_update_threshold: 25000
"#;
        let got: ConfigData = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(got.title_agent, Some("claude-sonnet-4-6".to_string()));
        assert_eq!(got.title_update_threshold, 25_000);
    }

    #[test]
    fn legacy_title_update_interval_secs_still_loads() {
        let yaml = "title_update_interval_secs: 30\ntitle_update_threshold: 25000\n";
        let got: ConfigData = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(got.title_update_threshold, 25_000);
    }
}

#[cfg(test)]
mod loop_detection_tests {
    use super::*;

    #[test]
    fn loop_detection_defaults_to_on_and_parses_from_yaml() {
        assert!(ConfigData::default().loop_detection.tool_calls);
        let data: ConfigData =
            serde_yaml::from_str("loop_detection:\n  tool_calls: false\n").unwrap();
        assert!(!data.loop_detection.tool_calls);
    }

    #[test]
    fn an_agent_override_wins_field_by_field() {
        let global = LoopDetectionConfig {
            tool_calls: false,
            ..LoopDetectionConfig::default()
        };
        assert!(
            global
                .resolve(Some(&LoopDetectionOverride {
                    tool_calls: Some(true),
                    ..LoopDetectionOverride::default()
                }))
                .tool_calls
        );
        assert!(
            !global
                .resolve(Some(&LoopDetectionOverride::default()))
                .tool_calls
        );
        assert!(!global.resolve(None).tool_calls);
    }

    #[test]
    fn output_detection_defaults_on_and_overrides_independently() {
        let global = LoopDetectionConfig::default();
        assert!(global.tool_calls && global.output);
        let data: ConfigData = serde_yaml::from_str("loop_detection:\n  output: false\n").unwrap();
        assert!(data.loop_detection.tool_calls);
        assert!(!data.loop_detection.output);
        let resolved = global.resolve(Some(&LoopDetectionOverride {
            output: Some(false),
            ..LoopDetectionOverride::default()
        }));
        assert!(resolved.tool_calls);
        assert!(!resolved.output);
    }

    #[test]
    fn an_empty_agent_override_keeps_protection_on() {
        // Protection is on by default, so an agent that writes an empty
        // `loop_detection:` block must not switch it off by accident.
        let on = LoopDetectionConfig::default();
        let unset = LoopDetectionOverride::default();
        assert!(on.resolve(Some(&unset)).tool_calls);
        assert!(on.resolve(None).tool_calls);
    }
}

#[cfg(test)]
mod run_limits_tests {
    use super::*;

    #[test]
    fn numeric_inherit_values_resolve_to_24_hours_or_configured_global() {
        for yaml in [
            "{}",
            "run_limits: {}",
            "run_limits:\n  timeout_secs: null",
            "run_limits:\n  timeout_secs: 0",
            "run_limits:\n  timeout_secs: -1",
            "run_limits:\n  timeout_secs: -9223372036854775808",
        ] {
            let config: ConfigData = serde_yaml::from_str(yaml).unwrap();
            assert_eq!(
                config.run_limits.resolve(None).timeout_secs.get(),
                86_400,
                "{yaml}"
            );
        }
        let global: RunLimitsConfig = serde_yaml::from_str("timeout_secs: 80").unwrap();
        for yaml in [
            "{}",
            "timeout_secs: null",
            "timeout_secs: 0",
            "timeout_secs: -1",
            "timeout_secs: -9223372036854775808",
        ] {
            let target: RunLimitsOverride = serde_yaml::from_str(yaml).unwrap();
            assert_eq!(
                global
                    .resolve(target.timeout_secs.as_ref())
                    .timeout_secs
                    .get(),
                80,
                "{yaml}"
            );
        }
    }

    #[test]
    fn positive_timeouts_allow_seven_and_thirty_days_and_serialize_as_numbers() {
        for seconds in [1, 3600, 604_800, 2_592_000] {
            let config: RunLimitsConfig =
                serde_yaml::from_str(&format!("timeout_secs: {seconds}")).unwrap();
            assert_eq!(config.resolve(None).timeout_secs.get(), seconds);
            assert_eq!(
                serde_json::to_value(config).unwrap()["timeout_secs"],
                seconds
            );
            let target = RunLimitsTimeout::Finite(std::num::NonZeroU64::new(seconds).unwrap());
            assert_eq!(
                RunLimitsConfig::default()
                    .resolve(Some(&target))
                    .timeout_secs
                    .get(),
                seconds
            );
        }
        assert!(!serde_yaml::to_string(&RunLimitsConfig::default())
            .unwrap()
            .contains("timeout_secs"));
    }

    #[test]
    fn strings_fractions_booleans_and_overflow_are_invalid() {
        for value in [
            "unlimited",
            "\"3600\"",
            "1.5",
            "-0.5",
            "true",
            "18446744073709551615",
            "9223372036854775807",
        ] {
            assert!(
                serde_yaml::from_str::<RunLimitsConfig>(&format!("timeout_secs: {value}")).is_err(),
                "{value}"
            );
        }
    }

    #[test]
    fn delegation_override_parser_uses_the_same_numeric_rules() {
        #[derive(Deserialize)]
        struct Call {
            #[serde(default, deserialize_with = "deserialize_timeout_override")]
            timeout_secs: Option<u64>,
        }
        for json in [
            "{}",
            "{\"timeout_secs\":null}",
            "{\"timeout_secs\":0}",
            "{\"timeout_secs\":-1}",
            "{\"timeout_secs\":-9223372036854775808}",
        ] {
            assert_eq!(
                serde_json::from_str::<Call>(json).unwrap().timeout_secs,
                None,
                "{json}"
            );
        }
        for seconds in [604_800, 2_592_000] {
            let call: Call =
                serde_json::from_str(&format!("{{\"timeout_secs\":{seconds}}}")).unwrap();
            assert_eq!(call.timeout_secs, Some(seconds));
        }
        for json in [
            "{\"timeout_secs\":\"unlimited\"}",
            "{\"timeout_secs\":1.5}",
            "{\"timeout_secs\":18446744073709551615}",
        ] {
            assert!(serde_json::from_str::<Call>(json).is_err(), "{json}");
        }
    }

    #[test]
    fn docs_config_yaml_examples_validate() {
        for seconds in [86400, 7200, 604800, 2_592_000] {
            let config: ConfigData =
                serde_yaml::from_str(&format!("run_limits:\n  timeout_secs: {seconds}\n")).unwrap();
            assert_eq!(config.run_limits.resolve(None).timeout_secs.get(), seconds);
        }
    }
}
