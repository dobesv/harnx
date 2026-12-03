//! Opt-in capture of prompt, reply and tool content on trace spans.
//!
//! Content capture is off unless the process environment turns it on (see
//! [`env`] and [`TraceContentCapture`]). When it is on, the LLM request and
//! tool spans carry the OpenTelemetry GenAI content attributes listed in
//! [`attr`], each a JSON string no larger than
//! [`TraceContentCapture::max_bytes`].
//!
//! The pieces callers combine:
//!
//! - [`TraceContentCapture::current`] returns the process configuration
//!   (parsed once from the environment), or a test override.
//! - [`TraceContentCapture::is_excluded_tool`] says whether a tool handles
//!   credentials, so its arguments and results become [`EXCLUDED`].
//! - [`redact_tool_value`] (tool span) and [`redact_model_value`] (spans of
//!   a model request) replace inline binary data in any other tool value.
//!   The tool span also drops user-only UI blocks; a model span keeps what
//!   the model received and drops only user-addressed A2UI resources.
//! - [`find_data_uris`] locates `data:` URIs in text, without percent
//!   decoding; the compaction transcript uses it too.
//! - [`serialized_len`] measures a value's original size before placeholders
//!   and exclusion, which is what `harnx.<attr>.bytes` reports;
//!   [`visible_len`] and [`model_visible_len`] measure it without the blocks
//!   the tool or model span leaves out.
//! - [`shrink`] fits a value under the byte cap while keeping its GenAI
//!   shape: it cuts long payload strings first and then drops whole elements
//!   as [`ShrinkPolicy`] allows. Identity fields (`role`, `type`, `id`, `name`,
//!   `mime_type`, `modality`) are never changed.
//! - [`record_content`] writes `<attr>`, `harnx.<attr>.bytes`,
//!   `harnx.<attr>.truncated` and, when elements were dropped,
//!   `harnx.<attr>.omitted` on a span. The span must declare those fields
//!   (as `tracing::field::Empty`) when it is created.

mod config;
mod current;
mod data_uri;
mod leaves;
mod omit;
mod record;
mod redact;
mod shrink;

pub use config::{
    TraceContentCapture, BUILTIN_EXCLUDED_NAMES, BUILTIN_EXCLUDED_SUFFIXES, DEFAULT_MAX_BYTES,
    MAX_MAX_BYTES, MIN_MAX_BYTES,
};
pub use current::ThreadCaptureOverride;
pub use data_uri::{
    contains_data_scheme, find_data_uris, is_mime_token, DataUriMatch, MAX_MIME_LEN, UNKNOWN_MIME,
};
pub use record::{bytes_field, omitted_field, record_content, record_value, truncated_field};
pub use redact::{
    has_user_only_blocks, is_user_only_block, model_visible_len, redact_data_uris,
    redact_model_value, redact_tool_value, redact_url_data_uris, split_data_uri, visible_len,
    walk_data_uri_string, walk_data_uri_text, walk_data_uris, DataUriRules, Redacted,
};
pub use shrink::{shrink, ShrinkPolicy, Shrunk, TRUNCATION_FLOOR_BYTES};

/// Call `f` on each prose string of the JSON Schema `schema`: the strings
/// the shrinker may cut in a tool definition's `parameters`. Object keys and
/// the values of structural keywords (`enum`, `const`, `required`, `type`,
/// `$ref`, `pattern`, property-name lists under `dependencies`, ...) are
/// skipped, since changing them changes what the schema means.
pub fn visit_schema_text(schema: &mut serde_json::Value, f: &mut dyn FnMut(&mut String)) {
    leaves::visit_schema(schema, f);
}

/// Replaces the arguments and result of a credential-handling tool.
pub const EXCLUDED: &str = "[excluded]";

/// Placeholder for content left out entirely, such as inline binary data or a
/// tool value too large to shrink: `[omitted N bytes]`.
pub fn omitted_placeholder(bytes: usize) -> String {
    format!("[omitted {bytes} bytes]")
}

/// Size in bytes of `value` serialized as compact JSON, without building the
/// string. Takes any serializable value, so a `&str` can be measured as the
/// JSON string it would become without first copying it into a `Value`.
pub fn serialized_len<T: serde::Serialize + ?Sized>(value: &T) -> usize {
    struct Counter(usize);
    impl std::io::Write for Counter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 += buf.len();
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut counter = Counter(0);
    // Writing a `Value` or a string to an infallible writer can't fail.
    let _ = serde_json::to_writer(&mut counter, value);
    counter.0
}

/// Environment variables that configure content capture.
pub mod env {
    /// Standard GenAI master switch.
    pub const CAPTURE_CONTENT: &str = "OTEL_INSTRUMENTATION_GENAI_CAPTURE_CONTENT";
    /// Older name of the standard master switch, read when
    /// [`CAPTURE_CONTENT`] is unset or empty.
    pub const CAPTURE_MESSAGE_CONTENT: &str = "OTEL_INSTRUMENTATION_GENAI_CAPTURE_MESSAGE_CONTENT";
    /// Per-kind override for system instructions, input messages and tool
    /// definitions.
    pub const CAPTURE_LLM_INPUT: &str = "HARNX_OTEL_CAPTURE_LLM_INPUT";
    /// Per-kind override for reply text, reasoning and tool calls.
    pub const CAPTURE_LLM_OUTPUT: &str = "HARNX_OTEL_CAPTURE_LLM_OUTPUT";
    /// Per-kind override for tool arguments and results.
    pub const CAPTURE_TOOL_CONTENT: &str = "HARNX_OTEL_CAPTURE_TOOL_CONTENT";
    /// Per-attribute byte cap.
    pub const CAPTURE_MAX_BYTES: &str = "HARNX_OTEL_CAPTURE_MAX_BYTES";
    /// Comma-separated tool-name suffixes added to the built-in exclusions.
    pub const CAPTURE_EXCLUDE_TOOLS: &str = "HARNX_OTEL_CAPTURE_EXCLUDE_TOOLS";

    /// Every variable above, for forwarding to trusted child processes and
    /// removing from untrusted ones.
    pub const ALL: [&str; 7] = [
        CAPTURE_CONTENT,
        CAPTURE_MESSAGE_CONTENT,
        CAPTURE_LLM_INPUT,
        CAPTURE_LLM_OUTPUT,
        CAPTURE_TOOL_CONTENT,
        CAPTURE_MAX_BYTES,
        CAPTURE_EXCLUDE_TOOLS,
    ];
}

/// GenAI content attribute names.
pub mod attr {
    /// Parts of the leading system messages ([`ShrinkPolicy::SystemInstructions`]).
    pub const SYSTEM_INSTRUCTIONS: &str = "gen_ai.system_instructions";
    /// Non-system messages sent to the model ([`ShrinkPolicy::InputMessages`]).
    pub const INPUT_MESSAGES: &str = "gen_ai.input.messages";
    /// Tool definitions sent to the model ([`ShrinkPolicy::ToolDefinitions`]).
    pub const TOOL_DEFINITIONS: &str = "gen_ai.tool.definitions";
    /// The model's reply ([`ShrinkPolicy::OutputMessages`]).
    pub const OUTPUT_MESSAGES: &str = "gen_ai.output.messages";
    /// A tool call's arguments ([`ShrinkPolicy::ToolValue`]).
    pub const TOOL_CALL_ARGUMENTS: &str = "gen_ai.tool.call.arguments";
    /// A tool call's result ([`ShrinkPolicy::ToolValue`]).
    pub const TOOL_CALL_RESULT: &str = "gen_ai.tool.call.result";
}
