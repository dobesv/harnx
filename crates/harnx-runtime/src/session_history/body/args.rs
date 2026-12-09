//! The body view's arguments: which fields it accepts, how they are
//! checked, and the part of the body they select.

use super::BodyRead;
use crate::nats_worker::session_read::{ReadOptions, ResolvedRead};
use fancy_regex::{Regex, RegexBuilder};
use harnx_core::session::SessionLogEntry;
use harnx_core::tool::ToolCall;
use serde::Deserialize;
use serde_json::{json, Map, Value};

/// Most body lines one request may name, by `limit` or a search range.
pub(crate) const MAX_BODY_LIMIT: u64 = 100_000;
/// Most context lines on each side of a grep match.
pub(crate) const MAX_CONTEXT: u64 = 100;
/// Backtracking steps one line's search may take. The default (1,000,000)
/// lets a pathological pattern spend seconds per line; a body has up to
/// 8 MiB of lines, so each line gets less.
const GREP_BACKTRACK_LIMIT: usize = 100_000;
/// Compiled-program and lazy-DFA size cap for the delegated regex engine,
/// so a large pattern fails to compile instead of growing without limit.
const GREP_REGEX_SIZE_LIMIT: usize = 2 * (1 << 20);

/// Fields ordinary history reads use that have no meaning for one result's
/// body. Each is rejected by name.
const REJECTED: [&str; 11] = [
    "select",
    "content_pointer",
    "section",
    "language",
    "max_depth",
    "entry_index",
    "text_regex",
    "types",
    "tool_name",
    "head_lines",
    "tail_lines",
];
/// Fields only the body view accepts.
const BODY_ONLY: [&str; 4] = ["grep", "context", "byte_limit", "open_round"];

/// The history tool's properties that only the body view uses.
pub(crate) fn properties() -> Map<String, Value> {
    json!({
        "grep": {"type": "string", "description": "Regex searched in each line of the result body. Requires view=body. Returns matching lines (n: text) with context lines (n- text) and -- between separate blocks; offset/limit then bound the lines searched."},
        "context": {"type": "integer", "minimum": 0, "maximum": MAX_CONTEXT, "description": "Lines of context before and after each grep match, default 0. Requires grep."},
        "byte_limit": {"type": "integer", "minimum": 1, "description": "With view=body, the most body bytes to return, starting at byte_offset (default 0). Pages end on a whole UTF-8 character, so a page is shorter when the limit falls inside one, and is that one character when the limit is smaller than it. Reads bytes instead of lines, so it cannot combine offset, limit, grep or context."},
        "open_round": {"type": "string", "description": "Set by a body read's continuation when the call's round was still open where a scan stopped, so a result logged without an id can still be paired with it. Pass it back unchanged; don't write one."},
    })
    .as_object()
    .cloned()
    .unwrap_or_default()
}

/// Whether the arguments ask for the body view.
pub(crate) fn requested(arguments: &Map<String, Value>) -> bool {
    arguments.get("view").and_then(Value::as_str) == Some("body")
}

/// Outside the body view, its own fields are an error rather than unknown
/// parameters: a model adding `grep` to an ordinary read gets told what it
/// is missing.
pub(crate) fn reject_outside_body(arguments: &Map<String, Value>) -> Result<(), String> {
    match BODY_ONLY.iter().find(|key| present(arguments, key)) {
        Some(key) => Err(format!("{key} requires view=\"body\" and call_id")),
        None => Ok(()),
    }
}

fn present(arguments: &Map<String, Value>, key: &str) -> bool {
    arguments.get(key).is_some_and(|value| !value.is_null())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BodyArguments {
    #[serde(default)]
    view: Option<String>,
    #[serde(default)]
    index_min: Option<u64>,
    #[serde(default)]
    index_max: Option<u64>,
    #[serde(default)]
    max_output_bytes: Option<u64>,
    #[serde(default)]
    offset: Option<u64>,
    #[serde(default)]
    limit: Option<u64>,
    #[serde(default)]
    grep: Option<String>,
    #[serde(default)]
    context: Option<u64>,
    #[serde(default)]
    byte_offset: Option<u64>,
    #[serde(default)]
    byte_limit: Option<u64>,
    #[serde(default)]
    open_round: Option<String>,
}

/// A round that held the call and was still open where an earlier scan
/// stopped: its calls entry and the ids of its calls, in order. A legacy
/// round's results carry no ids and replay pairs them with the calls by
/// position, so a scan that resumes after the calls entry needs them. The
/// argument is this object as JSON text: tool parameters stay scalars.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenRound {
    entry: u64,
    calls: Vec<Option<String>>,
}

impl OpenRound {
    /// The calls entry the round stands for, as replay's ordering sees it.
    fn into_entry(
        self,
        call_id: &str,
        index_min: Option<u64>,
    ) -> Result<(u64, SessionLogEntry), String> {
        if !self.calls.iter().any(|id| id.as_deref() == Some(call_id)) {
            return Err(format!("open_round does not hold call_id {call_id:?}"));
        }
        if index_min.is_none_or(|index_min| index_min <= self.entry) {
            return Err("open_round must come from before index_min".into());
        }
        let calls = self
            .calls
            .into_iter()
            .map(|id| ToolCall::new(String::new(), Value::Null, id, None))
            .collect();
        let entry = SessionLogEntry::ToolCalls {
            text: String::new(),
            thought: None,
            calls,
            timestamp: None,
            fence_token: None,
        };
        Ok((self.entry, entry))
    }
}

/// A grep request: what to search for, in which lines, with how much
/// context.
#[derive(Debug)]
pub(super) struct GrepQuery {
    pub(super) regex: Regex,
    pub(super) pattern: String,
    pub(super) context: usize,
    /// First line searched.
    pub(super) offset: usize,
    /// Lines searched from `offset`; the rest of the body when absent.
    pub(super) limit: Option<usize>,
}

/// What part of the body to return.
#[derive(Debug)]
pub(super) enum Selector {
    Lines {
        offset: usize,
        limit: Option<usize>,
    },
    Grep(GrepQuery),
    Bytes {
        byte_offset: usize,
        byte_limit: Option<usize>,
    },
}

impl BodyRead {
    // qual:allow(iosp) reason: "Argument validation: each check rejects one invalid combination before the next parsing step runs."
    /// Parse a `view: "body"` request. `call_id` and `jaq` were already
    /// taken off `arguments`; the rest must be body fields.
    pub(crate) fn parse(
        call_id: Option<String>,
        jaq: bool,
        mut arguments: Map<String, Value>,
    ) -> Result<(Self, ResolvedRead), String> {
        let call_id =
            call_id.ok_or("view=\"body\" requires call_id: the body view reads one tool result")?;
        arguments.retain(|_, value| !value.is_null());
        if jaq {
            return Err(rejected("jaq"));
        }
        if let Some(key) = REJECTED.iter().find(|key| arguments.contains_key(**key)) {
            return Err(rejected(key));
        }
        let parsed: BodyArguments = serde_json::from_value(Value::Object(arguments.clone()))
            .map_err(|error| format!("invalid arguments: {error}"))?;
        let read = ReadOptions {
            index_min: parsed.index_min,
            index_max: parsed.index_max,
            max_output_bytes: Some(
                parsed
                    .max_output_bytes
                    .unwrap_or(super::super::budget::HISTORY_DEFAULT_MAX_OUTPUT_BYTES as u64),
            ),
            ..Default::default()
        }
        .resolve()
        .map_err(|error| error.replace("read.", ""))?;
        let selector = Selector::parse(&parsed)?;
        let open_round = parsed
            .open_round
            .as_deref()
            .map(|text| {
                serde_json::from_str::<OpenRound>(text)
                    .map_err(|_| {
                        "open_round is not one a body read's continuation wrote".to_string()
                    })?
                    .into_entry(&call_id, parsed.index_min)
            })
            .transpose()?;
        arguments.remove("open_round");
        arguments.insert("call_id".into(), json!(call_id));
        debug_assert_eq!(parsed.view.as_deref(), Some("body"));
        Ok((
            Self {
                call_id,
                arguments,
                supplied_max: parsed.max_output_bytes,
                selector,
                open_round,
                index_min: parsed.index_min,
                ignore_system: false,
            },
            read,
        ))
    }
}

impl Selector {
    // qual:allow(iosp) reason: "Selector validation: each check rejects one invalid combination before choosing the line, grep or byte parser."
    fn parse(arguments: &BodyArguments) -> Result<Self, String> {
        let lines = arguments.offset.is_some()
            || arguments.limit.is_some()
            || arguments.grep.is_some()
            || arguments.context.is_some();
        let bytes = arguments.byte_offset.is_some() || arguments.byte_limit.is_some();
        if lines && bytes {
            return Err(
                "line selectors (offset, limit, grep, context) and byte selectors \
                        (byte_offset, byte_limit) cannot be combined"
                    .into(),
            );
        }
        if bytes {
            return Self::bytes(arguments);
        }
        let offset = arguments.offset.unwrap_or(1);
        if offset == 0 {
            return Err("offset must be a body line number, 1 or more".into());
        }
        let limit = arguments.limit;
        if limit.is_some_and(|limit| !(1..=MAX_BODY_LIMIT).contains(&limit)) {
            return Err(format!(
                "limit must be between 1 and {MAX_BODY_LIMIT} body lines"
            ));
        }
        let (offset, limit) = (offset as usize, limit.map(|limit| limit as usize));
        match &arguments.grep {
            Some(pattern) => Self::grep(pattern, arguments.context, offset, limit),
            None if arguments.context.is_some() => Err("context requires grep".into()),
            None => Ok(Self::Lines { offset, limit }),
        }
    }

    fn bytes(arguments: &BodyArguments) -> Result<Self, String> {
        if arguments.byte_limit == Some(0) {
            return Err("byte_limit must be greater than zero".into());
        }
        Ok(Self::Bytes {
            byte_offset: arguments.byte_offset.unwrap_or(0) as usize,
            byte_limit: arguments.byte_limit.map(|limit| limit as usize),
        })
    }

    fn grep(
        pattern: &str,
        context: Option<u64>,
        offset: usize,
        limit: Option<usize>,
    ) -> Result<Self, String> {
        let context = context.unwrap_or(0);
        if context > MAX_CONTEXT {
            return Err(format!("context must be between 0 and {MAX_CONTEXT}"));
        }
        let regex = RegexBuilder::new(pattern)
            .backtrack_limit(GREP_BACKTRACK_LIMIT)
            .delegate_size_limit(GREP_REGEX_SIZE_LIMIT)
            .delegate_dfa_size_limit(GREP_REGEX_SIZE_LIMIT)
            .build()
            .map_err(|error| format!("invalid grep regex: {error}"))?;
        Ok(Self::Grep(GrepQuery {
            regex,
            pattern: pattern.to_string(),
            context: context as usize,
            offset,
            limit,
        }))
    }
}

fn rejected(key: &str) -> String {
    format!(
        "view=\"body\" cannot be combined with {key}: the body view reads one result by call_id \
         (use grep, offset/limit or byte_offset/byte_limit inside it)"
    )
}
