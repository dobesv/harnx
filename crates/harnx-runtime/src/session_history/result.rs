//! Explicit result-body reads. Legacy YAML and structural navigation keep their byte spaces.
use crate::nats_worker::session_read::{
    entry_matches, EventWindow, LoadedWindow, ReadMode, ResolvedRead,
};
use fancy_regex::Regex;
use harnx_core::session::{SessionLogEntry, ToolOutput};
use serde::Deserialize;
use serde_json::{json, Map, Value};

mod lines;
use lines::ResultLines;

const MAX_CONTEXT_LINES: usize = 20;
const MAX_PATTERN_BYTES: usize = 4096;
const REGEX_BACKTRACK_LIMIT: usize = 10_000;
const RESULT_KEYS: [&str; 4] = ["grep", "context", "result_offset", "line_byte_offset"];

pub(super) fn properties() -> Map<String, Value> {
    json!({
        "grep":{"type":"string","description":"Regex search inside result bodies, not YAML. Implies view=result; optional call_id narrows the search. Results group by durable entry and call; follow continuation, including empty scan pages."},
        "context":{"type":"integer","minimum":0,"maximum":20,"description":"Original lines before/after each grep match (default 0). Requires grep. Overlapping context is merged."},
        "result_offset":{"type":"integer","minimum":0,"description":"Zero-based result ordinal within index_min, returned in result-view continuations. Keep all filters unchanged."},
        "line_byte_offset":{"type":"integer","minimum":0,"description":"UTF-8 byte offset within the original line selected by offset in view=result, for exact long-line recovery. Cannot combine grep."}
    }).as_object().cloned().unwrap_or_default()
}

#[derive(Debug, Clone, Default, Deserialize)]
pub(super) struct ResultRead {
    grep: Option<String>,
    context: Option<usize>,
    offset: Option<usize>,
    limit: Option<usize>,
    result_offset: Option<usize>,
    line_byte_offset: Option<usize>,
    #[serde(skip)]
    regex: Option<Regex>,
    #[serde(skip)]
    arguments: Value,
}

impl ResultRead {
    // qual:allow(iosp) — ordered bounded search applies entry/call filters before body projection and line matching; empty bodies advance within the same scan.
    pub(super) fn page(
        &self,
        window: LoadedWindow,
        read: &ResolvedRead,
        call_id: Option<&str>,
        structured: bool,
    ) -> Result<Value, String> {
        let (
            LoadedWindow::Sequential {
                entries,
                capped,
                scanned_through,
            },
            ReadMode::Sequential(sequence),
        ) = (window, &read.mode)
        else {
            return Err("result reads require a sequential history window".into());
        };
        let window = EventWindow {
            entries: &entries,
            capped,
            scanned_through,
        }
        .bounded(sequence);
        let mut candidates = window
            .entries
            .iter()
            .filter(|(index, entry)| entry_matches(sequence, *index, entry))
            .flat_map(|(index, entry)| {
                let results = match entry {
                    SessionLogEntry::ToolResults { results, .. } => results.as_slice(),
                    _ => &[],
                };
                results
                    .iter()
                    .enumerate()
                    .map(move |(ordinal, result)| (*index, ordinal, result))
            })
            .filter(|(index, ordinal, result)| {
                (Some(*index) != sequence.index_min || *ordinal >= self.result_offset.unwrap_or(0))
                    && self.matches(result, call_id)
            })
            .peekable();
        let scanned_next = window
            .capped
            .then(|| window.scanned_through.and_then(|n| n.checked_add(1)))
            .flatten()
            .filter(|n| sequence.index_max.is_none_or(|max| *n <= max));
        let mut cursor = self.clone();
        while let Some((index, ordinal, result)) = candidates.next() {
            let (text, encoding) = body(result)?;
            let lines = ResultLines::new(&text, &cursor)?;
            if !lines.is_empty() {
                let next = candidates
                    .peek()
                    .map(|(index, ordinal, _)| self.cursor(*index, *ordinal, 1, 0))
                    .or_else(|| scanned_next.map(|index| self.cursor(index, 0, 1, 0)));
                return lines.fit(json!({"index":index,"type":"tool_results","result_offset":ordinal,"call_id":result.id,"tool_name":result.name,"encoding":encoding}),next,&cursor,read.max_output_bytes,structured);
            }
            cursor.offset = Some(1);
            cursor.line_byte_offset = None;
        }
        let next = scanned_next;
        let page = json!({"view":"result","events":[],"truncated":next.is_some(),"next_index":next,"scanned_through":window.scanned_through,"continuation":next.map(|index| self.cursor(index, 0, 1, 0))});
        require_fit(page, read.max_output_bytes, structured)
    }

    fn matches(&self, result: &ToolOutput, call_id: Option<&str>) -> bool {
        call_id.is_none_or(|id| result.id.as_deref() == Some(id))
            && self.arguments["tool_name"]
                .as_str()
                .is_none_or(|name| result.name == name)
    }

    fn cursor(&self, index: u64, ordinal: usize, line: usize, byte: usize) -> Value {
        let mut args = self.arguments.clone();
        args["view"] = "result".into();
        args["index_min"] = index.into();
        args["result_offset"] = ordinal.into();
        args["offset"] = line.into();
        if self.grep.is_none() {
            args["line_byte_offset"] = byte.into();
        }
        args
    }
}

fn active(args: &Map<String, Value>) -> bool {
    args.get("view").and_then(Value::as_str) == Some("result")
        || RESULT_KEYS
            .iter()
            .any(|key| args.get(*key).is_some_and(|v| !v.is_null()))
        || (args.get("offset").is_some_and(|v| !v.is_null())
            && !args.get("select").is_some_and(|v| !v.is_null()))
}

fn validate_mode(args: &Map<String, Value>, jaq: bool) -> Result<(), String> {
    if args
        .get("view")
        .is_some_and(|v| !v.is_null() && !v.is_string())
    {
        return Err("view must be a string".into());
    }
    if jaq
        || [
            "head_lines",
            "tail_lines",
            "entry_index",
            "byte_offset",
            "select",
            "content_pointer",
            "section",
            "language",
            "max_depth",
        ]
        .iter()
        .any(|key| args.get(*key).is_some_and(|v| !v.is_null()))
    {
        return Err("result reads cannot combine jaq, head/tail, YAML byte continuation or structural navigation".into());
    }
    if args
        .get("view")
        .and_then(Value::as_str)
        .is_some_and(|v| v != "result")
    {
        return Err("grep and line controls require view=result".into());
    }
    Ok(())
}

fn body(result: &ToolOutput) -> Result<(String, &'static str), String> {
    if let Some(text) = result.output.as_str() {
        return Ok((text.into(), "text"));
    }
    if let Some(parts) = result.output.get("content").and_then(Value::as_array) {
        let text: Vec<_> = parts
            .iter()
            .filter(|p| p["type"] == "text")
            .filter_map(|p| p["text"].as_str())
            .collect();
        if !text.is_empty() {
            return Ok((text.join("\n"), "joined_text_blocks"));
        }
    }
    let mut output = result.output.clone();
    output.sort_all_objects();
    serde_json::to_string_pretty(&output)
        .map(|text| (text, "serialized_json"))
        .map_err(|e| e.to_string())
}

fn fits(page: &Value, budget: usize, structured: bool) -> bool {
    crate::tool::session_json_output(page.clone(), structured)
        .value
        .to_string()
        .len()
        <= budget
}

fn require_fit(page: Value, budget: usize, structured: bool) -> Result<Value, String> {
    if fits(&page, budget, structured) {
        Ok(page)
    } else {
        Err(
            "result read metadata or one character exceeds max_output_bytes; increase the budget"
                .into(),
        )
    }
}

#[cfg(test)]
mod tests;

fn take_fields(args: &mut Map<String, Value>) -> Value {
    let mut fields = Map::new();
    for key in [
        "grep",
        "context",
        "offset",
        "limit",
        "result_offset",
        "line_byte_offset",
    ] {
        if let Some(value) = args.remove(key) {
            fields.insert(key.into(), value);
        }
    }
    Value::Object(fields)
}

pub(super) fn extract(
    args: &mut Map<String, Value>,
    jaq: bool,
) -> Result<Option<ResultRead>, String> {
    if !active(args) {
        for key in RESULT_KEYS {
            args.remove(key);
        }
        return Ok(None);
    }
    validate_mode(args, jaq)?;
    let arguments = Value::Object(args.clone());
    args.remove("view");
    let mut request: ResultRead = serde_json::from_value(take_fields(args))
        .map_err(|e| format!("invalid result read: {e}"))?;
    validate(&request)?;
    request.regex = request
        .grep
        .as_deref()
        .map(|pattern| {
            fancy_regex::RegexBuilder::new(pattern)
                .backtrack_limit(REGEX_BACKTRACK_LIMIT)
                .build()
                .map_err(|e| format!("invalid grep: {e}"))
        })
        .transpose()?;
    request.arguments = arguments;
    Ok(Some(request))
}

pub(super) async fn render(
    source: &ResultRead,
    window: LoadedWindow,
    read: &ResolvedRead,
    call_id: Option<&str>,
    structured: bool,
) -> Result<Value, String> {
    let request = source.clone();
    let read = read.clone();
    let call_id = call_id.map(str::to_owned);
    tokio::task::spawn_blocking(move || request.page(window, &read, call_id.as_deref(), structured))
        .await
        .map_err(|e| format!("result search failed: {e}"))?
}

fn validate(request: &ResultRead) -> Result<(), String> {
    if request.offset == Some(0)
        || request.limit.is_some_and(|n| {
            !(1..=crate::nats_worker::session_read::MAX_READ_LIMIT as usize).contains(&n)
        })
    {
        return Err(
            "result offset must be positive and limit must be between 1 and 500 lines".into(),
        );
    }
    if request.context.is_some() && request.grep.is_none()
        || request.context.is_some_and(|n| n > MAX_CONTEXT_LINES)
    {
        return Err("context requires grep and must be between 0 and 20".into());
    }
    if request.grep.is_some() && request.line_byte_offset.is_some() {
        return Err("grep cannot combine line_byte_offset; use the returned read_arguments for exact line recovery".into());
    }
    if request
        .grep
        .as_ref()
        .is_some_and(|s| s.len() > MAX_PATTERN_BYTES)
    {
        return Err("grep pattern exceeds 4096 bytes".into());
    }
    Ok(())
}
