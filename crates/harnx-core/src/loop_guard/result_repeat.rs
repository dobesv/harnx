//! Recognises a large tool result the model already received before its
//! conversation was compacted.
//!
//! Compaction removes tool results from the model's context, so the model
//! asks for them again, the context fills, and compaction runs again. The
//! call-repetition guard cannot see this: it starts over at each compaction
//! because the model no longer has the earlier results. This guard keeps its
//! state across compactions instead and compares results by content, whatever
//! the arguments were, so the same file fetched with a different length limit
//! still matches.
//!
//! The first time a result comes back unchanged after a compaction it is
//! returned in full with a note. After that it is returned as a pointer to
//! where the body sits in the session log, when the agent has a tool to read
//! it from there. Responses that only ask again for results already pointed
//! to, or for history reads already withheld, end the turn.
//!
//! History reads go through the same steps, keyed by the history content
//! they delivered (see [`super::history_read`]), except the last: a pointer
//! to a history read would name another history read, so a history read
//! returned again after its re-read is withheld instead, with a note and no
//! way to read it back.

use super::digest::{call_result_fingerprint, to_hex, CallKey, Fingerprint};
use super::history_read::{content_print, history_reread_note};
use super::{RepetitionSource, RepetitionTerminal};
use crate::safety::format_size;
use crate::tool::ToolCall;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};

/// The tool an agent reads an earlier result back with. harnx-runtime serves
/// it and takes its name from here.
pub const HISTORY_TOOL: &str = "harnx_agent_session_history_read";

/// Results smaller than this are never tracked. A summary keeps most of a
/// small result, and status polls are small.
pub const RESULT_REPEAT_MIN_BYTES: usize = 8 * 1024;

/// How many results one turn remembers. The oldest are forgotten first.
pub const RESULT_REPEAT_MAX_TRACKED: usize = 2_000;

/// This many responses in a row that only ask again for results harnx has
/// already pointed to or withheld end the turn. The first pointer to a
/// result, or the first withholding, does not count: the model has not been
/// told about that result yet.
pub const POINTER_ROUNDS_BEFORE_STOP: usize = 3;

/// The value of a pointer's `loop_guard` field.
pub const POINTER_MARK: &str = "unchanged";

/// The value of the `loop_guard` field on a withheld history read.
pub const WITHHELD_MARK: &str = "withheld";

/// How the note on a result returned again after a compaction starts, so
/// [`super::strip_note`] can recognise one.
pub(super) const REREAD_NOTE_PREFIX: &str = "[harnx] Same result as before compaction: ";

/// [`REREAD_NOTE_PREFIX`] for a history read.
pub(super) const HISTORY_REREAD_NOTE_PREFIX: &str =
    "[harnx] Same history read as before compaction: ";

/// The earlier call whose result a later one repeated.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EarlierResult {
    /// Id of the call that last returned the body in full.
    pub call_id: Option<String>,
    pub tool: String,
    pub bytes: usize,
    pub sha256: String,
}

/// What the guard makes of one executed result.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ResultVerdict {
    /// Too small to track, or tracking is off.
    Untracked,
    /// Content this turn has not seen, or has seen only since the last
    /// compaction.
    Fresh,
    /// The same call returned different content before a compaction.
    Changed,
    /// Content from before a compaction, returned in full once more.
    Reread(EarlierResult),
    /// Content already returned again after a compaction; the body is not
    /// sent a third time.
    Pointer(EarlierResult),
    /// History content already returned again after a compaction; it is
    /// replaced by a note rather than a pointer, which would name another
    /// history read.
    Withheld(EarlierResult),
}

#[derive(Clone, Debug)]
struct Seen {
    call_id: Option<String>,
    tool: String,
    bytes: usize,
    // The compaction count when the body was last returned in full.
    epoch: usize,
    reread: bool,
    // A pointer to this result has been sent, or for a history read, it has
    // been withheld.
    pointed: bool,
}

#[derive(Debug, Default)]
struct RoundTally {
    // Results the model had already been pointed to, or history reads
    // already withheld, and asked for again.
    repeat_pointers: usize,
    others: usize,
}

/// State for one turn. A compaction advances it; only a user message clears
/// it.
#[derive(Debug, Default)]
pub struct ResultRepeatGuard {
    epoch: usize,
    seen: HashMap<Fingerprint, Seen>,
    // Insertion order of `seen`, for forgetting the oldest.
    order: VecDeque<Fingerprint>,
    // The last tracked content each call returned, to tell a changed source
    // from a new one.
    by_call: HashMap<CallKey, Fingerprint>,
    round: RoundTally,
    pointer_rounds: usize,
}

impl ResultRepeatGuard {
    /// The conversation was compacted: results recorded so far have left the
    /// model's context.
    pub fn compacted(&mut self) {
        self.epoch += 1;
    }

    /// Record one executed result as the tool returned it. `pointers` says
    /// whether the agent can read an earlier result back; without that a
    /// repeated result is always returned in full. A history read is keyed
    /// by the content it delivered, and is withheld rather than pointed to
    /// whatever `pointers` says.
    pub fn record(&mut self, call: &ToolCall, output: &Value, pointers: bool) -> ResultVerdict {
        let (fingerprint, bytes) = content_print(call, output);
        self.record_content(call, fingerprint, bytes, pointers)
    }

    pub(super) fn record_content(
        &mut self,
        call: &ToolCall,
        fingerprint: Fingerprint,
        bytes: usize,
        pointers: bool,
    ) -> ResultVerdict {
        if bytes < RESULT_REPEAT_MIN_BYTES {
            self.round.others += 1;
            return ResultVerdict::Untracked;
        }
        if call.name == HISTORY_TOOL {
            return self.record_history(call, fingerprint, bytes);
        }
        let epoch = self.epoch;
        let previous = self.by_call.insert(CallKey::of(call), fingerprint);
        let verdict = match self.seen.get_mut(&fingerprint) {
            Some(seen) if seen.epoch == epoch => ResultVerdict::Fresh,
            Some(seen) if seen.reread && pointers => {
                let again = std::mem::replace(&mut seen.pointed, true);
                if again {
                    self.round.repeat_pointers += 1;
                } else {
                    self.round.others += 1;
                }
                return ResultVerdict::Pointer(earlier(seen, &fingerprint));
            }
            Some(seen) => {
                let before = earlier(seen, &fingerprint);
                seen.reread = true;
                seen.epoch = epoch;
                seen.call_id = call.id.clone();
                ResultVerdict::Reread(before)
            }
            None => {
                self.remember(call, fingerprint, bytes);
                match previous {
                    Some(other) if other != fingerprint => ResultVerdict::Changed,
                    _ => ResultVerdict::Fresh,
                }
            }
        };
        self.round.others += 1;
        verdict
    }

    // The ladder for history reads. A pointer to a history read names another
    // history read, whose result wraps this one in a log entry: different,
    // larger content that is never the same twice, so pointers would only
    // nest. The last step withholds the content instead. Same-call change
    // tracking is skipped: the same arguments read different rows as the log
    // grows, which is not a source changing.
    fn record_history(
        &mut self,
        call: &ToolCall,
        fingerprint: Fingerprint,
        bytes: usize,
    ) -> ResultVerdict {
        let epoch = self.epoch;
        let verdict = match self.seen.get_mut(&fingerprint) {
            Some(seen) if seen.epoch == epoch => ResultVerdict::Fresh,
            Some(seen) if seen.reread => {
                // The first withholding tells the model something new, like a
                // first pointer; asking again after that is a repeat.
                let again = std::mem::replace(&mut seen.pointed, true);
                if again {
                    self.round.repeat_pointers += 1;
                } else {
                    self.round.others += 1;
                }
                return ResultVerdict::Withheld(earlier(seen, &fingerprint));
            }
            Some(seen) => {
                let before = earlier(seen, &fingerprint);
                seen.reread = true;
                seen.epoch = epoch;
                seen.call_id = call.id.clone();
                ResultVerdict::Reread(before)
            }
            None => {
                self.remember(call, fingerprint, bytes);
                ResultVerdict::Fresh
            }
        };
        self.round.others += 1;
        verdict
    }

    fn remember(&mut self, call: &ToolCall, fingerprint: Fingerprint, bytes: usize) {
        if self.order.len() >= RESULT_REPEAT_MAX_TRACKED {
            if let Some(oldest) = self.order.pop_front() {
                self.seen.remove(&oldest);
                self.by_call.retain(|_, print| *print != oldest);
            }
        }
        self.order.push_back(fingerprint);
        self.seen.insert(
            fingerprint,
            Seen {
                call_id: call.id.clone(),
                tool: call.name.clone(),
                bytes,
                epoch: self.epoch,
                reread: false,
                pointed: false,
            },
        );
    }

    /// Close a round after its results were recorded. Returns the stop when
    /// this was the last of [`POINTER_ROUNDS_BEFORE_STOP`] responses in a row
    /// that only asked again for results already pointed to or withheld. A
    /// round in which nothing ran changes nothing.
    pub fn end_round(&mut self) -> Option<RepetitionTerminal> {
        let round = std::mem::take(&mut self.round);
        if round.others > 0 {
            self.pointer_rounds = 0;
        } else if round.repeat_pointers > 0 {
            self.pointer_rounds += 1;
        }
        (self.pointer_rounds >= POINTER_ROUNDS_BEFORE_STOP).then_some(RepetitionTerminal {
            source: RepetitionSource::RepeatedResults,
            tool: None,
            count: Some(self.pointer_rounds),
        })
    }
}

/// Arguments for [`HISTORY_TOOL`] that read one earlier call and its result.
/// `entry` is the log entry a session message records for the call.
pub fn read_arguments(entry: Option<usize>, call_id: Option<&str>) -> Value {
    let mut arguments = serde_json::Map::new();
    if let Some(entry) = entry {
        // A message can record one less than the sequence the log gives its
        // entry, so the scan starts one early; the call id does the selecting.
        arguments.insert("index_min".into(), json!(entry.saturating_sub(1)));
        // The call and its result are separate entries.
        arguments.insert("limit".into(), json!(2));
    }
    if let Some(id) = call_id {
        arguments.insert("call_id".into(), json!(id));
    }
    Value::Object(arguments)
}

/// Arguments for [`HISTORY_TOOL`] that search one earlier result's body with
/// `view: "body"`. The `grep` value is a placeholder the agent replaces with
/// its own regex. `None` without a call id: the body view finds a result by
/// call id only, so an index-only row has nothing to search with.
pub fn search_arguments(entry: Option<usize>, call_id: Option<&str>) -> Option<Value> {
    let id = call_id?;
    let mut arguments = serde_json::Map::new();
    arguments.insert("call_id".into(), json!(id));
    if let Some(entry) = entry {
        // Same scan start as `read_arguments`.
        arguments.insert("index_min".into(), json!(entry.saturating_sub(1)));
    }
    arguments.insert("view".into(), json!("body"));
    arguments.insert("grep".into(), json!(SEARCH_PLACEHOLDER));
    Some(Value::Object(arguments))
}

/// What the `grep` value of [`search_arguments`] says: replace it.
pub const SEARCH_PLACEHOLDER: &str = "<regex>";

/// The note a pointer carries, as the model reads it.
pub fn pointer_note(pointer: &Value) -> Option<&str> {
    pointer.get("content")?.get(0)?.get("text")?.as_str()
}

fn earlier(seen: &Seen, fingerprint: &Fingerprint) -> EarlierResult {
    EarlierResult {
        call_id: seen.call_id.clone(),
        tool: seen.tool.clone(),
        bytes: seen.bytes,
        sha256: to_hex(fingerprint),
    }
}

impl EarlierResult {
    // Where the body is, as the model can name it.
    pub(super) fn place(&self, entry: Option<usize>) -> String {
        match (entry, &self.call_id) {
            (Some(entry), _) => format!("log entry {entry}"),
            (None, Some(id)) => format!("call `{id}`"),
            (None, None) => "an earlier call".to_string(),
        }
    }

    // Arguments that read the call and its result back with the history tool.
    fn read_arguments(&self, entry: Option<usize>) -> Value {
        read_arguments(entry, self.call_id.as_deref())
    }

    // How to read the body back: search it first when a call id allows, then
    // the bounded history read of the call and result.
    fn read_instructions(&self, entry: Option<usize>) -> String {
        let arguments = self.read_arguments(entry);
        let Some(search) = search_arguments(entry, self.call_id.as_deref()) else {
            return format!(
                "To read it, call `{HISTORY_TOOL}` with {arguments}; add `head_lines`, \
                 `tail_lines` or `max_output_bytes` to read less."
            );
        };
        format!(
            "To find something in it, call `{HISTORY_TOOL}` with {search}, replacing \
             {SEARCH_PLACEHOLDER} with a regex (add `context` for surrounding lines). To read the \
             call and its result as a bounded history read (previews may be cut), call \
             `{HISTORY_TOOL}` with {arguments}; add `head_lines`, `tail_lines` or \
             `max_output_bytes` to read less."
        )
    }

    /// The note appended to a result returned in full again after a
    /// compaction. `entry` is the log entry of the earlier call, when known.
    pub fn reread_note(&self, entry: Option<usize>, pointers: bool) -> String {
        let size = format_size(self.bytes);
        let place = self.place(entry);
        if self.tool == HISTORY_TOOL {
            return history_reread_note(&size, &place);
        }
        let next = if pointers {
            format!(
                "The next time a call returns this same content, harnx returns a pointer to it \
                 instead of the body, to be read with `{HISTORY_TOOL}`."
            )
        } else {
            "Requesting it again will return the same content.".to_string()
        };
        format!(
            "{REREAD_NOTE_PREFIX}`{tool}` returned this same {size} earlier in this conversation \
             ({place}), before it was summarized. Write down what you need from it in your reply \
             now, so it survives the next summary. {next}",
            tool = self.tool,
        )
    }

    /// What the model receives in place of a body it has already been sent
    /// again once. The note is a text block, the shape tool results usually
    /// have, so result templates and frontends show it. `sha256` and `bytes`
    /// let a replay tell which content the tool returned. `raw` is that
    /// output; when the call guard compares it by a different digest, as it
    /// does a failure with a recorded partial result, `call_sha256` holds it.
    pub fn pointer_output(&self, raw: &Value, entry: Option<usize>) -> Value {
        let size = format_size(self.bytes);
        let place = self.place(entry);
        let read = self.read_instructions(entry);
        let note = format!(
            "[harnx] Unchanged result: this call returned the same {size} that `{tool}` returned \
             earlier in this conversation ({place}). You were sent it again once after it was \
             summarized, so the body is not repeated here. {read} \
             harnx ends the turn after {POINTER_ROUNDS_BEFORE_STOP} responses in a row that only \
             ask again for results it has already pointed you to.",
            tool = self.tool,
        );
        let mut output = json!({
            "content": [{"type": "text", "text": note}],
            "loop_guard": POINTER_MARK,
            "bytes": self.bytes,
            "sha256": self.sha256,
        });
        let call_sha256 = to_hex(&call_result_fingerprint(raw));
        if call_sha256 != self.sha256 {
            output["call_sha256"] = json!(call_sha256);
        }
        if let Some(id) = &self.call_id {
            output["earlier_call_id"] = json!(id);
        }
        if let Some(entry) = entry {
            output["earlier_entry"] = json!(entry);
        }
        output
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::loop_guard::digest::fingerprint_sized;
    use crate::loop_guard::history_read::{history_fingerprint, stored_content};

    fn call(id: &str, url: &str) -> ToolCall {
        ToolCall::new(
            "fetch".to_string(),
            json!({"url": url}),
            Some(id.to_string()),
            None,
        )
    }

    fn body(seed: &str) -> Value {
        json!({"content": [{"type": "text", "text": seed.repeat(RESULT_REPEAT_MIN_BYTES)}]})
    }

    /// One response holding one call.
    fn round(
        guard: &mut ResultRepeatGuard,
        id: &str,
        url: &str,
        output: &Value,
    ) -> (ResultVerdict, Option<RepetitionTerminal>) {
        let verdict = guard.record(&call(id, url), output, true);
        (verdict, guard.end_round())
    }

    #[test]
    fn a_result_repeated_before_any_compaction_is_left_to_the_call_guard() {
        let mut guard = ResultRepeatGuard::default();
        assert_eq!(
            round(&mut guard, "1", "a", &body("a")).0,
            ResultVerdict::Fresh
        );
        assert_eq!(
            round(&mut guard, "2", "a", &body("a")).0,
            ResultVerdict::Fresh
        );
    }

    #[test]
    fn after_a_compaction_the_body_returns_once_and_then_as_a_pointer() {
        let mut guard = ResultRepeatGuard::default();
        round(&mut guard, "1", "a", &body("a"));
        guard.compacted();
        let ResultVerdict::Reread(first) = round(&mut guard, "2", "a", &body("a")).0 else {
            panic!("the first return after a compaction is in full");
        };
        assert_eq!(first.call_id.as_deref(), Some("1"));
        // Still in the model's context: the call guard's business.
        assert_eq!(
            round(&mut guard, "3", "a", &body("a")).0,
            ResultVerdict::Fresh
        );
        guard.compacted();
        let ResultVerdict::Pointer(pointer) = round(&mut guard, "4", "a", &body("a")).0 else {
            panic!("a body returned again once comes back as a pointer");
        };
        // The pointer names the most recent full copy.
        assert_eq!(pointer.call_id.as_deref(), Some("2"));
        assert_eq!(pointer.tool, "fetch");
    }

    #[test]
    fn content_matches_whatever_the_arguments_were() {
        let mut guard = ResultRepeatGuard::default();
        round(&mut guard, "1", "a?max_length=100000", &body("a"));
        guard.compacted();
        assert!(matches!(
            round(&mut guard, "2", "a?max_length=131072", &body("a")).0,
            ResultVerdict::Reread(_)
        ));
    }

    #[test]
    fn a_source_that_changed_is_returned_in_full() {
        let mut guard = ResultRepeatGuard::default();
        round(&mut guard, "1", "a", &body("a"));
        guard.compacted();
        assert_eq!(
            round(&mut guard, "2", "a", &body("b")).0,
            ResultVerdict::Changed
        );
        guard.compacted();
        // The new content is tracked from here like any other.
        assert!(matches!(
            round(&mut guard, "3", "a", &body("b")).0,
            ResultVerdict::Reread(_)
        ));
    }

    #[test]
    fn small_results_are_never_tracked() {
        let mut guard = ResultRepeatGuard::default();
        let poll = json!({"status": "running"});
        for epoch in 0..5 {
            assert_eq!(
                round(&mut guard, &epoch.to_string(), "job", &poll),
                (ResultVerdict::Untracked, None)
            );
            guard.compacted();
        }
    }

    fn history(id: &str, arguments: Value) -> ToolCall {
        ToolCall::new(
            HISTORY_TOOL.to_string(),
            arguments,
            Some(id.to_string()),
            None,
        )
    }

    /// The pointer's read form, which leaves the scan window open.
    fn pointer_read(id: &str) -> ToolCall {
        history(id, read_arguments(Some(3), Some("1")))
    }

    /// A page envelope as the history provider returns it: the JSON in a
    /// text block, and with `structured` also as `structuredContent`.
    fn page(seed: &str, scanned_through: u64, structured: bool) -> Value {
        page_with(seed, scanned_through, structured, json!(null), false)
    }

    fn page_with(
        seed: &str,
        scanned_through: u64,
        structured: bool,
        next_index: Value,
        truncated: bool,
    ) -> Value {
        let payload = json!({
            "events": [{
                "index": 3,
                "type": "tool_results",
                "text": seed.repeat(RESULT_REPEAT_MIN_BYTES),
                "budget": "a row field, not the envelope's",
            }],
            "truncated": truncated,
            "next_index": next_index,
            "omitted_ranges": [],
            "scanned_through": scanned_through,
            "effective_index_max": scanned_through,
            "budget": {"requested": 32768, "applied": 32768 - scanned_through, "reason": "headroom"},
        });
        let mut output = json!({"content": [{"type": "text", "text": payload.to_string()}]});
        if structured {
            output["structuredContent"] = payload;
        }
        output
    }

    /// A `view: "body"` result: plain text under a header naming its source.
    fn body_view(call_id: &str, entry: usize, seed: &str) -> Value {
        let text = format!(
            "[call_id \"{call_id}\" (fetch), entry {entry}: 1 lines]\n{}",
            seed.repeat(RESULT_REPEAT_MIN_BYTES)
        );
        json!({"content": [{"type": "text", "text": text}]})
    }

    fn history_round(
        guard: &mut ResultRepeatGuard,
        call: &ToolCall,
        output: &Value,
    ) -> (ResultVerdict, Option<RepetitionTerminal>) {
        let verdict = guard.record(call, output, true);
        (verdict, guard.end_round())
    }

    #[test]
    fn history_reads_are_never_pointed_to_and_are_withheld_on_repeat() {
        for pointers in [true, false] {
            let mut guard = ResultRepeatGuard::default();
            let read = |guard: &mut ResultRepeatGuard, id: &str, scanned: u64| {
                let verdict = guard.record(&pointer_read(id), &page("a", scanned, true), pointers);
                guard.end_round();
                verdict
            };
            assert_eq!(read(&mut guard, "h1", 10), ResultVerdict::Fresh);
            // Still in the model's context.
            assert_eq!(read(&mut guard, "h2", 11), ResultVerdict::Fresh);
            guard.compacted();
            let ResultVerdict::Reread(first) = read(&mut guard, "h3", 20) else {
                panic!("the first return after a compaction is in full");
            };
            assert_eq!(first.call_id.as_deref(), Some("h1"));
            let note = first.reread_note(Some(7), pointers);
            assert!(note.starts_with(HISTORY_REREAD_NOTE_PREFIX), "{note}");
            assert!(!note.contains("pointer"), "{note}");
            guard.compacted();
            for (id, scanned) in [("h4", 30), ("h5", 31)] {
                let ResultVerdict::Withheld(earlier) = read(&mut guard, id, scanned) else {
                    panic!("a history read returned again once is withheld");
                };
                // It names the most recent full copy.
                assert_eq!(earlier.call_id.as_deref(), Some("h3"));
                assert_eq!(earlier.tool, HISTORY_TOOL);
            }
            guard.compacted();
            assert!(matches!(
                read(&mut guard, "h6", 40),
                ResultVerdict::Withheld(_)
            ));
        }
    }

    #[test]
    fn only_drifting_envelope_fields_differ_so_the_read_repeats() {
        for structured in [false, true] {
            let mut guard = ResultRepeatGuard::default();
            let first = page("a", 10, structured);
            let later = page("a", 99, structured);
            assert_ne!(first, later);
            history_round(&mut guard, &pointer_read("h1"), &first);
            guard.compacted();
            assert!(
                matches!(
                    history_round(&mut guard, &pointer_read("h2"), &later).0,
                    ResultVerdict::Reread(_)
                ),
                "structured: {structured}"
            );
        }
    }

    #[test]
    fn a_read_that_now_offers_new_entries_is_fresh() {
        let mut guard = ResultRepeatGuard::default();
        let read = history("h", json!({"index_min": 3}));
        history_round(&mut guard, &read, &page("a", 10, false));
        guard.compacted();
        // The same rows, but now with a continuation to entries logged since.
        for (next_index, truncated) in [(json!(40), false), (json!(null), true)] {
            let output = page_with("a", 40, false, next_index, truncated);
            assert_eq!(
                history_round(&mut guard, &read, &output).0,
                ResultVerdict::Fresh
            );
        }
    }

    #[test]
    fn the_same_text_from_a_different_source_is_fresh() {
        let mut guard = ResultRepeatGuard::default();
        let search = |id: &str, of: &str| history(id, json!({"call_id": of, "view": "body"}));
        history_round(&mut guard, &search("h1", "c1"), &body_view("c1", 4, "a"));
        guard.compacted();
        assert_eq!(
            history_round(&mut guard, &search("h2", "c2"), &body_view("c2", 9, "a")).0,
            ResultVerdict::Fresh
        );
        // The first source is still recognised.
        assert!(matches!(
            history_round(&mut guard, &search("h3", "c1"), &body_view("c1", 4, "a")).0,
            ResultVerdict::Reread(_)
        ));
    }

    #[test]
    fn distinct_pages_greps_and_call_ids_are_fresh() {
        let mut guard = ResultRepeatGuard::default();
        let reads = [
            (
                "p1",
                json!({"call_id": "c1", "view": "body", "offset": 1}),
                "a",
            ),
            (
                "p2",
                json!({"call_id": "c1", "view": "body", "offset": 201}),
                "b",
            ),
            (
                "g1",
                json!({"call_id": "c1", "view": "body", "grep": "x"}),
                "c",
            ),
            ("c2", json!({"call_id": "c2", "view": "body"}), "d"),
        ];
        for pass in 0..3 {
            for (id, arguments, seed) in &reads {
                let call = history(&format!("{pass}{id}"), arguments.clone());
                let output = body_view("c1", 4, &format!("{seed}{pass}"));
                assert_eq!(
                    history_round(&mut guard, &call, &output),
                    (ResultVerdict::Fresh, None)
                );
            }
            guard.compacted();
        }
    }

    #[test]
    fn a_history_read_never_shares_state_with_an_ordinary_result() {
        let mut guard = ResultRepeatGuard::default();
        // An ordinary result taken to its pointer step...
        round(&mut guard, "1", "a", &body("a"));
        guard.compacted();
        round(&mut guard, "2", "a", &body("a"));
        guard.compacted();
        // ...is new content to a history read holding the same bytes.
        let read = history("h1", json!({"call_id": "1", "view": "body"}));
        assert_eq!(
            history_round(&mut guard, &read, &body("a")).0,
            ResultVerdict::Fresh
        );
        assert!(matches!(
            round(&mut guard, "3", "a", &body("a")).0,
            ResultVerdict::Pointer(_)
        ));
        // And the other way round.
        guard.compacted();
        assert!(matches!(
            history_round(&mut guard, &read, &body("a")).0,
            ResultVerdict::Reread(_)
        ));
        assert_eq!(
            round(&mut guard, "4", "b", &body("b")).0,
            ResultVerdict::Fresh
        );
    }

    #[test]
    fn withheld_history_reads_count_toward_the_stop() {
        let mut guard = ResultRepeatGuard::default();
        let read = |id: &str| history(id, json!({"call_id": "c1", "view": "body"}));
        let source = body_view("c1", 4, "h");
        for pass in 0..2 {
            round(&mut guard, &format!("{pass}a"), "a", &body("a"));
            history_round(&mut guard, &read(&format!("{pass}h")), &source);
            guard.compacted();
        }
        let first_pointer = round(&mut guard, "pa1", "a", &body("a"));
        assert!(matches!(first_pointer, (ResultVerdict::Pointer(_), None)));
        // One response that only asks again for a pointed result.
        assert_eq!(round(&mut guard, "pa2", "a", &body("a")).1, None);
        // The first withholding tells the model something new: the count
        // starts over.
        let first = history_round(&mut guard, &read("w1"), &source);
        assert!(matches!(first, (ResultVerdict::Withheld(_), None)));
        assert_eq!(round(&mut guard, "pa3", "a", &body("a")).1, None);
        let again = history_round(&mut guard, &read("w2"), &source);
        assert!(matches!(again, (ResultVerdict::Withheld(_), None)));
        assert!(matches!(
            guard.record(&read("w3"), &source, true),
            ResultVerdict::Withheld(_)
        ));
        guard.record(&call("pa4", "a"), &body("a"), true);
        let stop = guard.end_round().expect("three responses only asked again");
        assert_eq!(stop.source, RepetitionSource::RepeatedResults);
        assert_eq!(stop.count, Some(3));
    }

    /// A history page whose normalized size is exactly `size`, padded out
    /// past the threshold by a long envelope `budget` that normalization
    /// drops.
    fn page_of_normalized_size(size: usize) -> Value {
        let output = |pad: usize| {
            let payload = json!({
                "events": [{"index": 3, "text": "r".repeat(pad)}],
                "budget": {"reason": "b".repeat(RESULT_REPEAT_MIN_BYTES)},
            });
            json!({"content": [{"type": "text", "text": payload.to_string()}]})
        };
        let base = history_fingerprint(&output(0)).1;
        let page = output(size - base);
        assert_eq!(history_fingerprint(&page).1, size);
        assert!(fingerprint_sized(&page).1 > RESULT_REPEAT_MIN_BYTES);
        page
    }

    #[test]
    fn the_size_threshold_applies_to_the_normalized_history_read() {
        let mut guard = ResultRepeatGuard::default();
        let small = page_of_normalized_size(RESULT_REPEAT_MIN_BYTES - 1);
        for id in ["s1", "s2"] {
            assert_eq!(
                history_round(&mut guard, &pointer_read(id), &small),
                (ResultVerdict::Untracked, None)
            );
            guard.compacted();
        }
        let large = page_of_normalized_size(RESULT_REPEAT_MIN_BYTES);
        assert_eq!(
            history_round(&mut guard, &pointer_read("l1"), &large).0,
            ResultVerdict::Fresh
        );
        guard.compacted();
        assert!(matches!(
            history_round(&mut guard, &pointer_read("l2"), &large).0,
            ResultVerdict::Reread(_)
        ));
    }

    #[test]
    fn a_withheld_marker_names_both_digests_and_offers_no_read_back() {
        let mut live = ResultRepeatGuard::default();
        let raw = |scanned| page("a", scanned, true);
        for (id, scanned) in [("h1", 10), ("h2", 20)] {
            history_round(&mut live, &pointer_read(id), &raw(scanned));
            live.compacted();
        }
        let ResultVerdict::Withheld(earlier) =
            history_round(&mut live, &pointer_read("h3"), &raw(30)).0
        else {
            panic!("expected a withholding");
        };
        let marker = earlier.withheld_output(&raw(30));
        assert_eq!(marker["loop_guard"], WITHHELD_MARK);
        // Reading the earlier entry back would wrap the content in a new
        // envelope, so the marker doesn't say where it is.
        assert!(marker.get("earlier_call_id").is_none());
        assert!(marker.get("earlier_entry").is_none());
        let note = pointer_note(&marker).unwrap();
        assert!(note.contains("Withheld history read"), "{note}");
        assert!(note.contains("grep"), "{note}");
        // No arguments to repeat the read with.
        assert!(!note.contains("{\""), "{note}");
        assert!(!note.contains("pointer to"), "{note}");

        let stored = stored_content(HISTORY_TOOL, &marker).expect("a marker names its content");
        assert_eq!(stored.content, history_fingerprint(&raw(30)));
        assert_eq!(stored.raw, fingerprint_sized(&raw(30)).0);
        assert_eq!(marker["raw_bytes"], fingerprint_sized(&raw(30)).1);
        assert_ne!(stored.content.0, stored.raw);

        // Replayed from the marker, the result guard reaches the same verdict.
        let mut replay = ResultRepeatGuard::default();
        for (id, scanned) in [("h1", 10), ("h2", 20)] {
            history_round(&mut replay, &pointer_read(id), &raw(scanned));
            replay.compacted();
        }
        let (print, bytes) = stored.content;
        assert!(matches!(
            replay.record_content(&pointer_read("h3"), print, bytes, true),
            ResultVerdict::Withheld(_)
        ));
    }

    #[test]
    fn without_a_way_to_read_it_back_the_body_always_returns() {
        let mut guard = ResultRepeatGuard::default();
        guard.record(&call("1", "a"), &body("a"), false);
        for id in ["2", "3", "4"] {
            guard.compacted();
            assert!(matches!(
                guard.record(&call(id, "a"), &body("a"), false),
                ResultVerdict::Reread(_)
            ));
            assert_eq!(guard.end_round(), None);
        }
    }

    /// A guard that has already pointed the model to each of `urls`.
    fn primed(urls: &[&str]) -> ResultRepeatGuard {
        let mut guard = ResultRepeatGuard::default();
        for pass in 0..2 {
            for url in urls {
                round(&mut guard, &format!("{pass}{url}"), url, &body(url));
            }
            guard.compacted();
        }
        for url in urls {
            let first = round(&mut guard, &format!("first-{url}"), url, &body(url));
            assert!(matches!(first.0, ResultVerdict::Pointer(_)));
            // A first pointer tells the model something new.
            assert_eq!(first.1, None);
        }
        guard
    }

    #[test]
    fn three_responses_asking_again_for_pointed_results_end_the_turn() {
        let mut guard = primed(&["a", "b"]);
        guard.record(&call("p1", "a"), &body("a"), true);
        guard.record(&call("p2", "b"), &body("b"), true);
        assert_eq!(guard.end_round(), None);
        assert_eq!(round(&mut guard, "p3", "a", &body("a")).1, None);
        let stop = round(&mut guard, "p4", "b", &body("b")).1.unwrap();
        assert_eq!(stop.source, RepetitionSource::RepeatedResults);
        assert_eq!(stop.count, Some(3));
    }

    #[test]
    fn first_pointers_to_different_results_never_end_the_turn() {
        let urls: Vec<String> = (0..8).map(|i| format!("u{i}")).collect();
        let mut guard = ResultRepeatGuard::default();
        for pass in 0..2 {
            for url in &urls {
                round(&mut guard, &format!("{pass}{url}"), url, &body(url));
            }
            guard.compacted();
        }
        // One file per response, each pointed to for the first time.
        for url in &urls {
            let (verdict, stop) = round(&mut guard, &format!("p{url}"), url, &body(url));
            assert!(matches!(verdict, ResultVerdict::Pointer(_)));
            assert_eq!(stop, None);
        }
    }

    #[test]
    fn any_other_result_starts_the_pointer_count_over() {
        let mut guard = primed(&["a"]);
        for i in 0..6 {
            assert_eq!(round(&mut guard, &format!("p{i}"), "a", &body("a")).1, None);
            // A poll between the repeats is a different kind of work.
            let wait = round(&mut guard, &format!("w{i}"), "wait", &json!({"at": i}));
            assert_eq!(wait, (ResultVerdict::Untracked, None));
        }
    }

    #[test]
    fn a_round_in_which_nothing_ran_changes_nothing() {
        let mut guard = primed(&["a"]);
        round(&mut guard, "p1", "a", &body("a"));
        round(&mut guard, "p2", "a", &body("a"));
        // Every call of this response was refused by the call guard.
        assert_eq!(guard.end_round(), None);
        assert!(round(&mut guard, "p3", "a", &body("a")).1.is_some());
    }

    #[test]
    fn the_oldest_results_are_forgotten_first() {
        let mut guard = ResultRepeatGuard::default();
        for i in 0..=RESULT_REPEAT_MAX_TRACKED {
            let print = fingerprint_sized(&json!(i)).0;
            guard.record_content(
                &call("c", &i.to_string()),
                print,
                RESULT_REPEAT_MIN_BYTES,
                true,
            );
        }
        assert_eq!(guard.seen.len(), RESULT_REPEAT_MAX_TRACKED);
        assert_eq!(guard.by_call.len(), RESULT_REPEAT_MAX_TRACKED);
        assert!(!guard.seen.contains_key(&fingerprint_sized(&json!(0)).0));
    }

    /// A guard about to send its first pointer to "a".
    fn before_first_pointer() -> ResultRepeatGuard {
        let mut guard = ResultRepeatGuard::default();
        for pass in 0..2 {
            round(&mut guard, &pass.to_string(), "a", &body("a"));
            guard.compacted();
        }
        guard
    }

    #[test]
    fn a_stored_pointer_replays_as_the_content_it_names() {
        let mut live = before_first_pointer();
        let ResultVerdict::Pointer(earlier) = round(&mut live, "p", "a", &body("a")).0 else {
            panic!("expected a pointer");
        };
        let stored = earlier.pointer_output(&body("a"), Some(41));

        // The pointer stands for exactly the content the live guard hashed.
        let stored = stored_content("fs_read", &stored).expect("a pointer names its content");
        let (print, bytes) = stored.content;
        assert_eq!((print, bytes), fingerprint_sized(&body("a")));
        // The call guard compares a successful result whole.
        assert_eq!(stored.raw, print);
        let mut replay = before_first_pointer();
        assert!(matches!(
            replay.record_content(&call("p", "a"), print, bytes, true),
            ResultVerdict::Pointer(_)
        ));
        // A body is not a pointer.
        assert!(stored_content("fs_read", &body("a")).is_none());
    }

    #[test]
    fn only_a_history_read_can_carry_a_withheld_marker() {
        let print = history_fingerprint(&page("a", 1, false));
        let earlier = EarlierResult {
            call_id: Some("h1".into()),
            tool: HISTORY_TOOL.into(),
            bytes: print.1,
            sha256: crate::loop_guard::digest::to_hex(&print.0),
        };
        let marker = earlier.withheld_output(&page("a", 2, false));
        assert!(stored_content(HISTORY_TOOL, &marker).is_some());
        // On another tool the same fields came from the tool, not harnx.
        assert!(stored_content("fs_read", &marker).is_none());
        // A pointer is harnx's on any tool.
        let pointer = earlier.pointer_output(&body("a"), None);
        assert!(stored_content("fs_read", &pointer).is_some());
    }

    #[test]
    fn the_pointer_says_how_to_read_the_body_back() {
        let earlier = EarlierResult {
            call_id: Some("call-7".into()),
            tool: "fetch".into(),
            bytes: 40_000,
            sha256: "ab".repeat(32),
        };
        let pointer = earlier.pointer_output(&body("a"), Some(412));
        assert_eq!(pointer["loop_guard"], POINTER_MARK);
        assert_eq!(pointer["earlier_entry"], 412);
        assert_eq!(pointer["earlier_call_id"], "call-7");
        let note = pointer_note(&pointer).unwrap();
        let search = r#"{"call_id":"call-7","index_min":411,"view":"body","grep":"<regex>"}"#;
        let read = r#"{"index_min":411,"limit":2,"call_id":"call-7"}"#;
        // The search form comes first, then the bounded read of the call and result.
        let (found_search, found_read) = (note.find(search), note.find(read));
        assert!(found_search.is_some() && found_read.is_some(), "{note}");
        assert!(found_search < found_read, "{note}");
        assert!(
            note.contains("bounded history read (previews may be cut)"),
            "{note}"
        );
        assert!(!note.contains("whole result"), "{note}");
        assert!(note.contains("39.1KB"), "{note}");
        // Without a log entry the call id alone finds it.
        let note = pointer_note(&earlier.pointer_output(&body("a"), None))
            .unwrap()
            .to_string();
        assert!(
            note.contains(r#"{"call_id":"call-7","view":"body","grep":"<regex>"}"#),
            "{note}"
        );
        assert!(note.contains(r#"with {"call_id":"call-7"};"#), "{note}");
    }

    #[test]
    fn a_pointer_without_a_call_id_keeps_the_whole_read_and_no_grep_hint() {
        let earlier = EarlierResult {
            call_id: None,
            tool: "fetch".into(),
            bytes: 40_000,
            sha256: "ab".repeat(32),
        };
        let pointer = earlier.pointer_output(&body("a"), Some(412));
        let note = pointer_note(&pointer).unwrap();
        assert!(
            note.contains(r#"with {"index_min":411,"limit":2};"#),
            "{note}"
        );
        assert!(!note.contains("grep"), "{note}");
        assert!(!note.contains("\"view\""), "{note}");
        assert_eq!(search_arguments(Some(412), None), None);
    }

    #[test]
    fn the_reread_note_only_promises_a_pointer_the_agent_can_follow() {
        let earlier = EarlierResult {
            call_id: None,
            tool: "fetch".into(),
            bytes: 9_000,
            sha256: String::new(),
        };
        assert!(earlier.reread_note(Some(3), true).contains(HISTORY_TOOL));
        let plain = earlier.reread_note(None, false);
        assert!(plain.starts_with(REREAD_NOTE_PREFIX));
        assert!(!plain.contains(HISTORY_TOOL));
        assert!(plain.contains("an earlier call"));
    }
}
