//! Parsing the content-capture switches from the environment.

use super::env;

/// Default per-attribute byte cap.
pub const DEFAULT_MAX_BYTES: usize = 65_536;
/// Smallest accepted byte cap; smaller values are raised to it.
pub const MIN_MAX_BYTES: usize = 1_024;
/// Largest accepted byte cap; larger values are lowered to it.
pub const MAX_MAX_BYTES: usize = 262_144;

/// Tool-name suffixes whose tools handle credentials. Matching by suffix also
/// catches prefixed names such as `pkg__aws_creds_environment`.
/// `reviews_link_plan` returns a plan review link whose `?token=` opens the
/// review, so its result is a credential too.
pub const BUILTIN_EXCLUDED_SUFFIXES: [&str; 7] = [
    "proxy_auth_environment",
    "aws_creds_environment",
    "k8s_creds_environment",
    "_connect",
    "_disconnect",
    "_credential_status",
    "reviews_link_plan",
];

/// Tool names excluded only as a whole name. The credential toolsets
/// (`harnx-aws-creds`, `harnx-k8s-creds`, `harnx-proxy-auth`) register
/// `environment` over NATS, and the runtime still routes that raw name for
/// older sessions, so it is the same tool as `aws_creds_environment`. It isn't
/// a suffix: that would also exclude unrelated tools such as
/// `deploy_environment`. Another tool named exactly `environment` is
/// excluded too. `link_plan` is the raw NATS alias of `reviews_link_plan`,
/// kept routable for the same reason; as a suffix it would also catch
/// unrelated tools such as `unlink_plan`.
pub const BUILTIN_EXCLUDED_NAMES: [&str; 2] = ["environment", "link_plan"];

/// Which content kinds go on trace spans, and how large each attribute may be.
///
/// Read from the environment once per process by
/// [`current`](Self::current); see [`env`] for the variables.
///
/// The standard master switch ([`env::CAPTURE_CONTENT`], falling back to
/// [`env::CAPTURE_MESSAGE_CONTENT`] when unset or empty) turns every kind on
/// for `SPAN_ONLY`, `SPAN_AND_EVENT` or `true` (any case). Any other value is
/// off. Each `HARNX_OTEL_CAPTURE_*` kind switch, when set to `1`, `true`,
/// `yes` or `on` (or `0`, `false`, `no`, `off`), wins over the master switch;
/// unset or empty follows it, and anything else is off with a warning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceContentCapture {
    /// System instructions, input messages and tool definitions.
    pub llm_input: bool,
    /// Reply text, reasoning and tool calls.
    pub llm_output: bool,
    /// Tool arguments and results.
    pub tool_content: bool,
    /// Per-attribute cap on the serialized JSON, in bytes.
    pub max_bytes: usize,
    /// Tool-name suffixes to exclude: the built-in list followed by any from
    /// [`env::CAPTURE_EXCLUDE_TOOLS`].
    pub excluded_suffixes: Vec<String>,
}

impl Default for TraceContentCapture {
    fn default() -> Self {
        Self::disabled()
    }
}

impl TraceContentCapture {
    /// Nothing captured; default cap and built-in exclusions.
    pub fn disabled() -> Self {
        Self {
            llm_input: false,
            llm_output: false,
            tool_content: false,
            max_bytes: DEFAULT_MAX_BYTES,
            excluded_suffixes: BUILTIN_EXCLUDED_SUFFIXES.map(str::to_owned).to_vec(),
        }
    }

    /// Every kind captured; default cap and built-in exclusions.
    // qual:api
    pub fn all_enabled() -> Self {
        Self {
            llm_input: true,
            llm_output: true,
            tool_content: true,
            ..Self::disabled()
        }
    }

    /// Whether any content kind is captured.
    pub fn any_enabled(&self) -> bool {
        self.llm_input || self.llm_output || self.tool_content
    }

    /// Whether `tool_name` ends with one of the excluded suffixes or is one
    /// of [`BUILTIN_EXCLUDED_NAMES`].
    pub fn is_excluded_tool(&self, tool_name: &str) -> bool {
        BUILTIN_EXCLUDED_NAMES.contains(&tool_name)
            || self
                .excluded_suffixes
                .iter()
                .any(|suffix| tool_name.ends_with(suffix.as_str()))
    }

    /// Parse the process environment, logging a warning for each variable
    /// with a value it can't use.
    ///
    /// A value that isn't valid Unicode is invalid, not unset: it reaches the
    /// parser with U+FFFD in place of the bad bytes, which no switch accepts,
    /// so that switch is off and doesn't fall back to the master switch. An
    /// exclusion list that isn't valid Unicode turns all capture off.
    pub fn from_env() -> Self {
        Self::from_lookup(|name| std::env::var_os(name).map(lossy_value))
    }

    /// Parse variables from `lookup` instead of the process environment,
    /// logging a warning for each unusable value.
    // qual:allow(iosp) — parse, then log each warning.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Self {
        let (config, warnings) = Self::parse(lookup);
        for warning in warnings {
            log::warn!("{warning}");
        }
        config
    }

    /// Parse variables from `lookup`, returning the warnings instead of
    /// logging them.
    // qual:allow(iosp) — reads each variable and assembles the result.
    pub fn parse(lookup: impl Fn(&str) -> Option<String>) -> (Self, Vec<String>) {
        let mut warnings = Vec::new();
        let value = |name: &str| lookup(name).filter(|value| !value.trim().is_empty());
        let master = master_switch(&value, &mut warnings);
        let mut kind = |name: &str| kind_switch(name, value(name), master, &mut warnings);
        let llm_input = kind(env::CAPTURE_LLM_INPUT);
        let llm_output = kind(env::CAPTURE_LLM_OUTPUT);
        let tool_content = kind(env::CAPTURE_TOOL_CONTENT);
        let max_bytes = max_bytes(value(env::CAPTURE_MAX_BYTES), &mut warnings);
        let mut excluded_suffixes = Self::disabled().excluded_suffixes;
        if let Some(extra) = value(env::CAPTURE_EXCLUDE_TOOLS) {
            // A list with bytes that weren't Unicode can't be trusted to
            // name every tool it was meant to, so nothing is captured.
            // The value isn't quoted: a mangled list may hold tool names
            // or other text that has no place in a log.
            if extra.contains(char::REPLACEMENT_CHARACTER) {
                warnings.push(format!(
                    "{} is not valid Unicode; trace content capture stays off",
                    env::CAPTURE_EXCLUDE_TOOLS
                ));
                return (Self::disabled(), warnings);
            }
            excluded_suffixes.extend(
                extra
                    .split(',')
                    .map(str::trim)
                    .filter(|suffix| !suffix.is_empty())
                    .map(str::to_owned),
            );
        }
        let config = Self {
            llm_input,
            llm_output,
            tool_content,
            max_bytes,
            excluded_suffixes,
        };
        (config, warnings)
    }
}

/// An environment value as text; bytes that aren't Unicode become U+FFFD.
fn lossy_value(value: std::ffi::OsString) -> String {
    value
        .into_string()
        .unwrap_or_else(|raw| raw.to_string_lossy().into_owned())
}

fn master_switch(value: &impl Fn(&str) -> Option<String>, warnings: &mut Vec<String>) -> bool {
    let Some((name, raw)) = [env::CAPTURE_CONTENT, env::CAPTURE_MESSAGE_CONTENT]
        .into_iter()
        .find_map(|name| value(name).map(|raw| (name, raw)))
    else {
        return false;
    };
    match raw.trim().to_ascii_lowercase().as_str() {
        "span_only" | "span_and_event" | "true" => true,
        "no_content" | "event_only" | "false" => false,
        _ => {
            warnings.push(format!(
                "{name}={raw:?} is not one of SPAN_ONLY, SPAN_AND_EVENT, EVENT_ONLY, \
                 NO_CONTENT, true or false; trace content capture stays off"
            ));
            false
        }
    }
}

fn kind_switch(name: &str, raw: Option<String>, master: bool, warnings: &mut Vec<String>) -> bool {
    let Some(raw) = raw else {
        return master;
    };
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => true,
        "0" | "false" | "no" | "off" => false,
        _ => {
            warnings.push(format!(
                "{name}={raw:?} is not one of 1/true/yes/on or 0/false/no/off; \
                 this content kind stays off"
            ));
            false
        }
    }
}

fn max_bytes(raw: Option<String>, warnings: &mut Vec<String>) -> usize {
    let Some(raw) = raw else {
        return DEFAULT_MAX_BYTES;
    };
    let digits = raw.trim();
    // A digit string too long for u128 is still a number, just a huge one.
    let parsed = digits
        .bytes()
        .all(|byte| byte.is_ascii_digit())
        .then(|| digits.parse::<u128>().unwrap_or(u128::MAX));
    let name = env::CAPTURE_MAX_BYTES;
    match parsed {
        None | Some(0) => {
            warnings.push(format!(
                "{name}={raw:?} is not a positive number; using {DEFAULT_MAX_BYTES}"
            ));
            DEFAULT_MAX_BYTES
        }
        Some(n) if n < MIN_MAX_BYTES as u128 => {
            warnings.push(format!(
                "{name}={n} is below {MIN_MAX_BYTES}; using {MIN_MAX_BYTES}"
            ));
            MIN_MAX_BYTES
        }
        Some(n) if n > MAX_MAX_BYTES as u128 => {
            warnings.push(format!(
                "{name}={n} is above {MAX_MAX_BYTES}; using {MAX_MAX_BYTES}"
            ));
            MAX_MAX_BYTES
        }
        Some(n) => n as usize,
    }
}
