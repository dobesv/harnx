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
//! to end the turn.

use super::digest::{fingerprint_sized, from_hex, to_hex, CallKey, Fingerprint};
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
/// already pointed to end the turn. The first pointer to a result does not
/// count: the model has not been told about that result yet.
pub const POINTER_ROUNDS_BEFORE_STOP: usize = 3;

/// The value of a pointer's `loop_guard` field.
pub const POINTER_MARK: &str = "unchanged";

/// How the note on a result returned again after a compaction starts, so
/// [`super::strip_note`] can recognise one.
pub(super) const REREAD_NOTE_PREFIX: &str = "[harnx] Same result as before compaction: ";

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
}

#[derive(Clone, Debug)]
struct Seen {
    call_id: Option<String>,
    tool: String,
    bytes: usize,
    // The compaction count when the body was last returned in full.
    epoch: usize,
    reread: bool,
    // A pointer to this result has been sent.
    pointed: bool,
}

#[derive(Debug, Default)]
struct RoundTally {
    // Results the model had already been pointed to and asked for again.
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
    /// repeated result is always returned in full.
    pub fn record(&mut self, call: &ToolCall, output: &Value, pointers: bool) -> ResultVerdict {
        let (fingerprint, bytes) = fingerprint_sized(output);
        self.record_content(call, fingerprint, bytes, pointers)
    }

    pub(super) fn record_content(
        &mut self,
        call: &ToolCall,
        fingerprint: Fingerprint,
        bytes: usize,
        pointers: bool,
    ) -> ResultVerdict {
        // A pointer to a history read names another history read, whose
        // result wraps this one in a log entry: different, larger content
        // that is never the same twice, so pointers would only nest.
        if bytes < RESULT_REPEAT_MIN_BYTES || call.name == HISTORY_TOOL {
            self.round.others += 1;
            return ResultVerdict::Untracked;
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
    /// that only asked again for results already pointed to. A round in
    /// which nothing ran changes nothing.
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

/// The content a stored pointer stands for: its fingerprint and size. `None`
/// when `pointer` is not a pointer.
pub(super) fn pointer_content(pointer: &Value) -> Option<(Fingerprint, usize)> {
    if pointer.get("loop_guard").and_then(Value::as_str) != Some(POINTER_MARK) {
        return None;
    }
    let fingerprint = from_hex(pointer.get("sha256")?.as_str()?)?;
    let bytes = pointer.get("bytes")?.as_u64()? as usize;
    Some((fingerprint, bytes))
}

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
    fn place(&self, entry: Option<usize>) -> String {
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
    /// let a replay tell which content the tool returned.
    pub fn pointer_output(&self, entry: Option<usize>) -> Value {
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

    #[test]
    fn history_reads_are_never_pointed_to() {
        let mut guard = ResultRepeatGuard::default();
        let history = |id: &str| {
            ToolCall::new(
                HISTORY_TOOL.to_string(),
                json!({"call_id": "1", "index_min": 3, "limit": 2}),
                Some(id.to_string()),
                None,
            )
        };
        for (epoch, id) in ["h1", "h2", "h3"].into_iter().enumerate() {
            assert_eq!(
                guard.record(&history(id), &body("a"), true),
                ResultVerdict::Untracked,
                "epoch {epoch}"
            );
            assert_eq!(guard.end_round(), None);
            guard.compacted();
        }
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
        let stored = earlier.pointer_output(Some(41));

        // The pointer stands for exactly the content the live guard hashed.
        let (print, bytes) = pointer_content(&stored).expect("a pointer names its content");
        assert_eq!((print, bytes), fingerprint_sized(&body("a")));
        let mut replay = before_first_pointer();
        assert!(matches!(
            replay.record_content(&call("p", "a"), print, bytes, true),
            ResultVerdict::Pointer(_)
        ));
        // A body is not a pointer.
        assert_eq!(pointer_content(&body("a")), None);
    }

    #[test]
    fn the_pointer_says_how_to_read_the_body_back() {
        let earlier = EarlierResult {
            call_id: Some("call-7".into()),
            tool: "fetch".into(),
            bytes: 40_000,
            sha256: "ab".repeat(32),
        };
        let pointer = earlier.pointer_output(Some(412));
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
        let note = pointer_note(&earlier.pointer_output(None))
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
        let pointer = earlier.pointer_output(Some(412));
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
