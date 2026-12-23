//! The identity of what a [`HISTORY_TOOL`] read delivered.
//!
//! A history read's envelope carries fields that change on every call even
//! when the rows it delivers don't: an open-ended read reports how far it
//! scanned (`scanned_through`, `effective_index_max`), and `budget` reports
//! the byte budget it was held to. Hashing the raw output would make every
//! repeat look new, so the result guard hashes the envelope without those
//! fields. Everything else stays: rows, continuation offsets, `next_index`
//! and `truncated`, so a read that now offers new entries is new content.
//!
//! The same goes for the two other ways a read differs without delivering
//! anything new. A script's call also gets the page as `structuredContent`,
//! a copy of what the text block holds, so that copy is left out whenever a
//! text block is there. And a `view: "body"` read's header ends with
//! `; held to N of M bytes to leave room before compaction` when its budget
//! was lowered, which changes with the budget, so that suffix is left out.
//!
//! The live guard and the replay both go through [`history_fingerprint`], so
//! they agree on what counts as the same read.
//!
//! [`HISTORY_TOOL`]: super::HISTORY_TOOL

use super::digest::{fingerprint_sized, fingerprint_sized_in, from_hex, to_hex, Fingerprint};
use super::result_repeat::{
    EarlierResult, HISTORY_REREAD_NOTE_PREFIX, HISTORY_TOOL, POINTER_MARK,
    POINTER_ROUNDS_BEFORE_STOP, WITHHELD_MARK,
};
use crate::safety::format_size;
use crate::tool::ToolCall;
use serde_json::{json, Map, Value};

/// Top-level envelope fields that change between identical reads. harnx-runtime
/// writes them: `scanned_through` and `effective_index_max` in
/// `nats_worker::subagent_toolset::session_read::page` and
/// `session_history::navigation::chronology`, `budget` in
/// `session_history::budget`. A field added there that drifts between
/// identical reads belongs here too.
const DRIFTING_FIELDS: [&str; 3] = ["scanned_through", "effective_index_max", "budget"];

/// Hash domain for history reads, so a history read never shares ladder
/// state with an ordinary tool result that happens to hold the same bytes.
const HISTORY_DOMAIN: &str = "harnx-history-read";

/// A history read's output without what drifts between identical reads.
/// Only the top level of a JSON envelope is touched: a text content block
/// holding a JSON object, which is how the history provider returns a page.
/// `structuredContent` is dropped when a text block holds the read, since
/// it only repeats it for a script. Other text (the body view) keeps
/// everything but its header's budget note.
pub fn normalize_history_output(output: &Value) -> Value {
    let mut normalized = output.clone();
    let Value::Object(map) = &mut normalized else {
        return normalized;
    };
    let mut has_text = false;
    if let Some(Value::Array(blocks)) = map.get_mut("content") {
        for block in blocks {
            let Some(text) = block.get("text").and_then(Value::as_str) else {
                continue;
            };
            has_text = true;
            if let Some(envelope) = parsed_envelope(text) {
                // Replacing the text with the parsed object also makes the
                // key order and whitespace of the serialization irrelevant.
                block["text"] = Value::Object(envelope);
            } else if let Some(text) = without_budget_note(text) {
                block["text"] = Value::String(text);
            }
        }
    }
    if has_text {
        map.shift_remove("structuredContent");
    } else if let Some(Value::Object(structured)) = map.get_mut("structuredContent") {
        strip(structured);
    }
    normalized
}

/// The end of a body view header whose budget the headroom clamp lowered,
/// as harnx-runtime's `session_history::body::budget_note` writes it.
const BUDGET_NOTE_END: &str = " bytes to leave room before compaction]";
const BUDGET_NOTE_START: &str = "; held to ";

/// `text` without the budget note at the end of its first line, when that
/// line is a body view header (`[call_id ...]`) carrying one.
fn without_budget_note(text: &str) -> Option<String> {
    if !text.starts_with("[call_id ") {
        return None;
    }
    let header_end = text.find('\n').unwrap_or(text.len());
    let header = text[..header_end].strip_suffix(BUDGET_NOTE_END)?;
    let start = header.rfind(BUDGET_NOTE_START)?;
    // "N of M": two byte counts, so a body that happens to contain the
    // words isn't touched.
    let (applied, requested) = header[start + BUDGET_NOTE_START.len()..].split_once(" of ")?;
    let is_count = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !is_count(applied) || !is_count(requested) {
        return None;
    }
    Some(format!("{}]{}", &header[..start], &text[header_end..]))
}

/// The fingerprint and size of [`normalize_history_output`], in the history
/// hash domain.
pub(crate) fn history_fingerprint(output: &Value) -> (Fingerprint, usize) {
    fingerprint_sized_in(HISTORY_DOMAIN, &normalize_history_output(output))
}

fn parsed_envelope(text: &str) -> Option<Map<String, Value>> {
    // Cheap check first: the body view returns large plain text.
    if !text.trim_start().starts_with('{') {
        return None;
    }
    match serde_json::from_str(text) {
        Ok(Value::Object(mut map)) => {
            strip(&mut map);
            Some(map)
        }
        _ => None,
    }
}

fn strip(map: &mut Map<String, Value>) {
    for field in DRIFTING_FIELDS {
        map.remove(field);
    }
}

/// The fingerprint and size the result guard keys `output` by: the history
/// content a history read delivered, or the whole output of any other tool.
pub(super) fn content_print(call: &ToolCall, output: &Value) -> (Fingerprint, usize) {
    if call.name == HISTORY_TOOL {
        history_fingerprint(output)
    } else {
        fingerprint_sized(output)
    }
}

/// What a stored pointer or withheld marker stands for.
pub(super) struct StoredContent {
    /// The fingerprint and size the result guard keyed the content by.
    pub(super) content: (Fingerprint, usize),
    /// The fingerprint the call guard compared the tool's output by. For a
    /// pointer it matches the content's unless the marker says otherwise.
    pub(super) raw: Fingerprint,
    /// The size of that output, which is what the live run left out of the
    /// conversation when it stored the marker instead.
    pub(super) raw_bytes: usize,
}

/// Whether harnx wrote `stored` in place of what a call to `tool` returned:
/// a refusal, a stop, a pointer or a withheld marker. A withheld-shaped
/// result from any tool but a history read is the tool's own output, since
/// harnx only withholds history reads, and the live guards judged it as
/// such.
pub(super) fn is_harnx_marker(tool: &str, stored: &Value) -> bool {
    match stored.get("loop_guard") {
        None => false,
        Some(mark) => tool == HISTORY_TOOL || mark.as_str() != Some(WITHHELD_MARK),
    }
}

/// The content a stored pointer or withheld marker stands for, as the
/// stored result of a call to `tool`. `None` when `marker` is neither, or is
/// a withheld marker on anything but a history read: harnx only withholds
/// history reads, so on another tool the fields came from the tool itself.
pub(super) fn stored_content(tool: &str, marker: &Value) -> Option<StoredContent> {
    let mark = marker.get("loop_guard").and_then(Value::as_str)?;
    let known = match mark {
        POINTER_MARK => true,
        WITHHELD_MARK => tool == HISTORY_TOOL,
        _ => false,
    };
    if !known {
        return None;
    }
    let fingerprint = from_hex(marker.get("sha256")?.as_str()?)?;
    let bytes = marker.get("bytes")?.as_u64()? as usize;
    // Every withheld marker harnx has written carries both raw fields, so a
    // marker missing either isn't one of ours. A fallback to the content
    // digest would feed the call guard a digest it never saw live.
    let (raw, raw_bytes) = if mark == WITHHELD_MARK {
        (
            from_hex(marker.get("raw_sha256")?.as_str()?)?,
            marker.get("raw_bytes")?.as_u64()? as usize,
        )
    } else {
        let call = marker.get("call_sha256").and_then(Value::as_str);
        (call.and_then(from_hex).unwrap_or(fingerprint), bytes)
    };
    Some(StoredContent {
        content: (fingerprint, bytes),
        raw,
        raw_bytes,
    })
}

/// The re-read note for a history read of `size` first delivered at
/// `place`: the content can't be pointed to, so the model is told to keep
/// what it needs before the next summary.
pub(super) fn history_reread_note(size: &str, place: &str) -> String {
    format!(
        "{HISTORY_REREAD_NOTE_PREFIX}this call delivered the same {size} of session \
         history that `{HISTORY_TOOL}` delivered earlier in this conversation ({place}), \
         before it was summarized. Write down what you need from it now, in your reply or \
         your compaction notes, so it survives the next summary. After the next summary, \
         reading the same history again returns a short note instead of the content."
    )
}

impl EarlierResult {
    /// What the model receives in place of a history read whose content it
    /// was already sent again once after a compaction. Unlike a pointer it
    /// offers no way to read the content back: that would be the same read.
    /// `sha256` and `bytes` identify the history content, which is what the
    /// result guard compared; `raw_sha256` and `raw_bytes` identify `raw`,
    /// the output the tool returned, which is what the call guard saw. A
    /// replay feeds each guard its own.
    ///
    /// It doesn't name the earlier call or its log entry either. Reading that
    /// entry back returns the content wrapped in a new envelope, which the
    /// guard counts as fresh, and the nesting starts over.
    pub fn withheld_output(&self, raw: &Value) -> Value {
        let size = format_size(self.bytes);
        let note = format!(
            "[harnx] Withheld history read: this call delivered the same {size} of session history \
             that `{HISTORY_TOOL}` delivered earlier in this conversation, and you were \
             already sent it again once after it was summarized, so it is not repeated here. Rely \
             on what you wrote down from it, your notes and the summary. To see a different part, \
             narrow the read: search with `view: \"body\"` and `grep`, or use a different \
             `offset`, `index_min` or `select`. harnx ends the turn after \
             {POINTER_ROUNDS_BEFORE_STOP} responses in a row that only ask again for content it \
             has already withheld or pointed you to."
        );
        let (raw_print, raw_bytes) = fingerprint_sized(raw);
        json!({
            "content": [{"type": "text", "text": note}],
            "loop_guard": WITHHELD_MARK,
            "bytes": self.bytes,
            "sha256": self.sha256,
            "raw_bytes": raw_bytes,
            "raw_sha256": to_hex(&raw_print),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn page(scanned_through: u64, budget: Value) -> Value {
        json!({
            "events": [{"index": 3, "type": "message", "text": "hello", "budget": "kept"}],
            "truncated": false,
            "next_index": null,
            "scanned_through": scanned_through,
            "effective_index_max": scanned_through,
            "budget": budget,
        })
    }

    fn provider(payload: &Value, structured: bool) -> Value {
        let mut output = json!({"content": [{"type": "text", "text": payload.to_string()}]});
        if structured {
            output["structuredContent"] = payload.clone();
        }
        output
    }

    #[test]
    fn drifting_fields_are_removed_from_a_provider_envelope() {
        for structured in [false, true] {
            let first = provider(&page(10, json!({"applied": 4096})), structured);
            let second = provider(&page(17, Value::Null), structured);
            assert_ne!(first, second);
            assert_eq!(
                normalize_history_output(&first),
                normalize_history_output(&second),
                "structured: {structured}"
            );
            assert_eq!(history_fingerprint(&first), history_fingerprint(&second));
        }
    }

    #[test]
    fn nested_keys_with_drifting_names_are_kept() {
        let output = provider(&page(10, Value::Null), true);
        let normalized = normalize_history_output(&output);
        assert_eq!(
            normalized["content"][0]["text"]["events"][0]["budget"],
            "kept"
        );
        assert!(normalized["content"][0]["text"]
            .get("scanned_through")
            .is_none());
        // Without a text block, structuredContent is what's left to hash.
        let structured_only = json!({"structuredContent": page(10, json!({"applied": 1}))});
        let normalized = normalize_history_output(&structured_only);
        assert_eq!(
            normalized["structuredContent"]["events"][0]["budget"],
            "kept"
        );
        assert!(normalized["structuredContent"].get("budget").is_none());
    }

    #[test]
    fn the_script_copy_of_a_page_does_not_change_its_fingerprint() {
        let plain = provider(&page(10, Value::Null), false);
        let scripted = provider(&page(11, json!({"applied": 4096})), true);
        assert_eq!(history_fingerprint(&plain), history_fingerprint(&scripted));
        // A different page is still different, with or without the copy.
        let mut other = page(10, Value::Null);
        other["truncated"] = json!(true);
        assert_ne!(
            history_fingerprint(&plain),
            history_fingerprint(&provider(&other, true))
        );
    }

    /// A body view response as the provider writes it, with the header's
    /// budget note when `held` names the applied and requested budgets.
    fn body_view(held: Option<(u64, u64)>, body: &str, structured: bool) -> Value {
        let note = held
            .map(|(applied, requested)| {
                format!("; held to {applied} of {requested} bytes to leave room before compaction")
            })
            .unwrap_or_default();
        let text = format!(
            "[call_id \"c1\" (fs_read), entry 4: 3 lines, 18 bytes; lines 1-3 of 3{note}]\n{body}\n[end of body]"
        );
        let mut output = json!({"content": [{"type": "text", "text": text}]});
        if structured {
            output["structuredContent"] = json!({"status": "found", "budget": {"applied": 1}});
        }
        output
    }

    #[test]
    fn a_body_view_header_budget_note_does_not_change_its_fingerprint() {
        let body = "one\ntwo\nthree";
        let unclamped = history_fingerprint(&body_view(None, body, false));
        for held in [(4096, 65536), (5000, 65536)] {
            for structured in [false, true] {
                assert_eq!(
                    history_fingerprint(&body_view(Some(held), body, structured)),
                    unclamped,
                    "{held:?} structured: {structured}"
                );
            }
        }
        // The body itself still counts.
        assert_ne!(
            history_fingerprint(&body_view(Some((4096, 65536)), "one\ntwo\nfour", false)),
            unclamped
        );
    }

    #[test]
    fn only_a_body_view_header_loses_a_budget_note() {
        let note = "; held to 4096 of 65536 bytes to leave room before compaction]";
        // Not a header: the line belongs to the body or another view.
        assert_eq!(without_budget_note(&format!("[other{note}\nbody")), None);
        // Words that aren't byte counts.
        assert_eq!(
            without_budget_note(
                "[call_id \"c1\" (x), entry 1; held to some of many bytes to leave room before compaction]"
            ),
            None
        );
        // Only the header: a note-like line further down stays.
        let text = format!("[call_id \"c1\" (x), entry 1]\n[x{note}");
        assert_eq!(without_budget_note(&text), None);
        assert_eq!(
            without_budget_note(&format!("[call_id \"c1\" (x), entry 1{note}\nbody")),
            Some("[call_id \"c1\" (x), entry 1]\nbody".to_string())
        );
    }

    #[test]
    fn plain_text_is_left_alone() {
        let output = json!({"content": [{"type": "text", "text": "[call_id \"c1\" (fs_read), entry 4]\n{\"scanned_through\": 1}"}]});
        assert_eq!(normalize_history_output(&output), output);
    }

    #[test]
    fn only_a_history_read_stores_a_withheld_marker_of_harnx() {
        let withheld = json!({"loop_guard": WITHHELD_MARK, "bytes": 1});
        assert!(is_harnx_marker(HISTORY_TOOL, &withheld));
        assert!(!is_harnx_marker("fs_read", &withheld));
        for mark in [POINTER_MARK, "refused", "stopped"] {
            let stored = json!({"loop_guard": mark});
            assert!(is_harnx_marker("fs_read", &stored), "{mark}");
            assert!(is_harnx_marker(HISTORY_TOOL, &stored), "{mark}");
        }
        assert!(!is_harnx_marker("fs_read", &json!({"content": []})));
    }

    #[test]
    fn the_history_domain_is_separate_from_ordinary_results() {
        let output = json!({"content": [{"type": "text", "text": "x"}]});
        assert_ne!(
            history_fingerprint(&output).0,
            super::super::digest::fingerprint_sized(&output).0
        );
        assert_eq!(
            history_fingerprint(&output).1,
            super::super::digest::fingerprint_sized(&output).1
        );
    }
}
