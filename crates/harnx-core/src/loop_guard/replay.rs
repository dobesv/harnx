//! Replays a stored session through the live guards, for
//! `harnx dump session --check-loop-detection`: its tool calls through the
//! tool-call guard and its saved replies through the repeated-output rule.

use super::digest::fingerprint_sized;
use super::history_read::{is_harnx_marker, stored_content};
use super::output_repeat::{detect_in_text, OutputChannel, RepeatedTail};
use super::result_repeat::ResultVerdict;
use super::tool_repeat::{strip_note, GuardModes, RepeatNote, ToolRepeatGuard, ToolRepeatVerdict};
use crate::message::MessageRole;
use crate::runtime_note::is_reserved_message_id;
use crate::safety::format_size;
use crate::session::{SessionLogEntry, ToolOutput};
use crate::tool::ToolCall;
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

/// How the live guard would have reacted to a call.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LoopCheckEventKind {
    /// The call ran and its result repeated, so the live run would have
    /// appended a note to the result.
    Note,
    /// The live run would not have executed the call.
    Refusal,
    /// The live run would have ended the turn at this call.
    Stop,
    /// The call returned a large result the model already had from before a
    /// compaction. The live run returns it in full once more, with a note.
    RepeatedResult,
    /// The same again later: the live run returns a pointer to the earlier
    /// result instead of the body.
    Pointer,
    /// A history read that delivered history content the model was already
    /// sent again once after a compaction: the live run withholds it.
    WithheldHistory,
    /// The live run would have ended the turn after this call, because
    /// several responses in a row only asked again for results it had
    /// already pointed to or withheld.
    NoProgressStop,
}

/// One call the live guard would have reacted to.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LoopCheckEvent {
    /// Log sequence of the entry that requested the call.
    pub seq: u64,
    /// When the call was requested; `None` when the log carries no time for it.
    pub timestamp: Option<DateTime<Utc>>,
    pub kind: LoopCheckEventKind,
    pub tool: String,
    pub arguments: Value,
    /// Identical calls with identical results the guard counted in its window
    /// when it reacted. For a no-progress stop, the responses in a row that
    /// only asked again for results already pointed to or withheld.
    pub count: usize,
    /// Size of the repeated result, for the events about one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<usize>,
}

/// What the session's large tool results did across its compactions.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
pub struct ResultStats {
    pub compactions: usize,
    /// Results large enough to be compared across compactions.
    pub tracked: usize,
    /// Results the model already had from before a compaction, returned in
    /// full again.
    pub repeated: usize,
    pub repeated_bytes: usize,
    /// Results a live run returns as pointers, and the bytes it leaves out.
    pub pointers: usize,
    pub pointer_bytes: usize,
    /// History reads a live run withholds, and the bytes it leaves out.
    pub withheld: usize,
    pub withheld_bytes: usize,
    /// Calls that returned different content than before a compaction.
    pub changed: usize,
}

/// A saved reply the live output guard would have stopped.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct OutputCheckEvent {
    /// Log sequence of the entry holding the reply.
    pub seq: u64,
    pub timestamp: Option<DateTime<Utc>>,
    pub channel: OutputChannel,
    /// The repeated unit, cut to 120 characters.
    pub unit: String,
    pub unit_len: usize,
    /// Characters into the channel when the repeat was found.
    pub at_char: usize,
}

impl OutputCheckEvent {
    fn new(
        seq: u64,
        timestamp: Option<DateTime<Utc>>,
        channel: OutputChannel,
        tail: RepeatedTail,
    ) -> Self {
        Self {
            seq,
            timestamp,
            channel,
            unit_len: tail.unit.chars().count(),
            unit: tail.unit.chars().take(120).collect(),
            at_char: tail.at_char,
        }
    }
}

/// One reply's two channels.
struct ReplyText<'a> {
    answer: &'a str,
    thinking: Option<&'a str>,
}

impl<'a> ReplyText<'a> {
    /// The reply of a response that asked for tool calls. A thought saved
    /// apart is the thinking as it is; without one, the text can still hold
    /// the reasoning inline, as a saved message does.
    fn of_tool_calls(text: &'a str, thought: Option<&'a str>) -> Self {
        match thought {
            Some(_) => Self {
                answer: text,
                thinking: thought,
            },
            None => Self::from_saved(text),
        }
    }

    /// A saved reply keeps its reasoning inline as `<think>\n…\n</think>\n`
    /// before the answer; split it back into the two channels.
    fn from_saved(text: &'a str) -> Self {
        let split = text
            .strip_prefix("<think>\n")
            .and_then(|rest| rest.split_once("\n</think>\n"));
        match split {
            Some((thinking, answer)) => Self {
                answer,
                thinking: Some(thinking),
            },
            None => Self {
                answer: text,
                thinking: None,
            },
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct LoopCheckReport {
    /// Every call in the log, including those after a stop that the replay
    /// did not decide.
    pub tool_calls: usize,
    pub events: Vec<LoopCheckEvent>,
    /// Saved replies the output guard would have stopped. A stream the live
    /// guard stopped was never saved, so it cannot appear here.
    pub output_events: Vec<OutputCheckEvent>,
    pub results: ResultStats,
}

impl LoopCheckReport {
    pub fn count(&self, kind: LoopCheckEventKind) -> usize {
        self.events
            .iter()
            .filter(|event| event.kind == kind)
            .count()
    }

    pub fn render_text(&self) -> String {
        let mut out = String::new();
        self.render_tool_events(&mut out);
        self.render_output_events(&mut out);
        self.render_summaries(&mut out);
        self.render_limits(&mut out);
        out
    }

    fn render_tool_events(&self, out: &mut String) {
        for event in &self.events {
            let time = format_time(event.timestamp);
            let what = kind_label(event.kind);
            let arguments: String = event.arguments.to_string().chars().take(120).collect();
            let detail = match (event.kind, event.bytes) {
                (LoopCheckEventKind::NoProgressStop, _) => {
                    format!(
                        "{} responses in a row only asked again for results already pointed to or withheld",
                        event.count
                    )
                }
                (_, Some(bytes)) => format!("{} already sent", format_size(bytes)),
                (_, None) => format!("{} identical", event.count),
            };
            let _ = writeln!(
                out,
                "seq {} {time} {what}: {} {arguments} ({detail})",
                event.seq, event.tool
            );
        }
    }

    fn render_output_events(&self, out: &mut String) {
        for event in &self.output_events {
            let time = format_time(event.timestamp);
            let channel = channel_label(event.channel);
            let _ = writeln!(
                out,
                "seq {} {time} repeated {channel}: {:?} (unit of {} chars, caught at char {})",
                event.seq, event.unit, event.unit_len, event.at_char
            );
        }
    }

    fn render_summaries(&self, out: &mut String) {
        let _ = writeln!(
            out,
            "{} tool calls: {} notes, {} refusals, {} stops.",
            self.tool_calls,
            self.count(LoopCheckEventKind::Note),
            self.count(LoopCheckEventKind::Refusal),
            self.count(LoopCheckEventKind::Stop),
        );
        let results = &self.results;
        let _ = writeln!(
            out,
            "{} large results over {} compactions: {} repeated from before a compaction ({}), \
             {} of them as pointers ({} left out), {} withheld history reads ({} left out), {} \
             changed, {} no-progress stops.",
            results.tracked,
            results.compactions,
            results.repeated + results.pointers + results.withheld,
            format_size(results.repeated_bytes + results.pointer_bytes + results.withheld_bytes),
            results.pointers,
            format_size(results.pointer_bytes),
            results.withheld,
            format_size(results.withheld_bytes),
            results.changed,
            self.count(LoopCheckEventKind::NoProgressStop),
        );
        let answers = self
            .output_events
            .iter()
            .filter(|event| event.channel == OutputChannel::Answer)
            .count();
        let _ = writeln!(
            out,
            "{} repeated outputs ({answers} answer, {} thinking).",
            self.output_events.len(),
            self.output_events.len() - answers
        );
    }

    fn render_limits(&self, out: &mut String) {
        out.push_str(
            "Replay limits: after a refusal the real session may have run the call and gone on, \
             so later events may differ from a live run; after a stop the replay skips to the \
             next turn; a response stopped for repeating itself was never saved, so only saved \
             replies are checked for repeated output; repeated results are judged as if the \
             agent could read earlier results back, and results inside a `bash` script are not \
             seen.\n",
        );
    }
}

/// Format a timestamp for text output.
fn format_time(timestamp: Option<DateTime<Utc>>) -> String {
    timestamp
        .map(|t| t.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_else(|| "-".to_string())
}

/// Label for a loop check event kind.
fn kind_label(kind: LoopCheckEventKind) -> &'static str {
    match kind {
        LoopCheckEventKind::Note => "note",
        LoopCheckEventKind::Refusal => "refused",
        LoopCheckEventKind::Stop | LoopCheckEventKind::NoProgressStop => "turn stopped",
        LoopCheckEventKind::RepeatedResult => "repeated result",
        LoopCheckEventKind::Pointer => "pointer",
        LoopCheckEventKind::WithheldHistory => "withheld history",
    }
}

/// Label for an output channel.
fn channel_label(channel: OutputChannel) -> &'static str {
    match channel {
        OutputChannel::Answer => "answer",
        OutputChannel::Thinking => "thinking",
    }
}

/// Replay `entries` (as returned by `apply_log_mutations_nats`). The guard
/// resets where the live one does: each user message and each turn end. A
/// compaction starts the count of identical calls over and keeps the record
/// of which results the model was sent.
pub fn check_session(entries: &[(u64, SessionLogEntry)]) -> LoopCheckReport {
    let mut replay = Replay::default();
    replay.guard.configure(GuardModes {
        pointers: true,
        ..GuardModes::default()
    });
    for (seq, entry) in entries {
        replay.apply(*seq, entry);
    }
    replay.report
}

/// A stored result as the tool returned it, without the note a guarded
/// session added. `None` for a call the live guard refused or stopped: it
/// never ran, so its stored result is harnx's own. The replay can still have
/// let such a call run, because its clock and the live guard's differ
/// slightly at the edge of the window. `None` too for a pointer or withheld
/// marker, which stands for content the replay decodes separately.
fn tool_output(tool: &str, stored: &Value) -> Option<Value> {
    (!is_harnx_marker(tool, stored)).then(|| strip_note(tool, stored))
}

/// A call as the log recorded it: where it sits and when it was requested.
struct LoggedCall {
    call: ToolCall,
    at: DateTime<Utc>,
    seq: u64,
}

#[derive(Default)]
struct Replay {
    guard: ToolRepeatGuard,
    // Calls the guard let through, waiting for their result by call id.
    pending: HashMap<String, LoggedCall>,
    // Compaction logs the messages it keeps a second time, with their ids.
    seen_messages: HashSet<String>,
    seen_calls: HashSet<String>,
    stopped: bool,
    clock: Option<DateTime<Utc>>,
    report: LoopCheckReport,
}

impl Replay {
    fn apply(&mut self, seq: u64, entry: &SessionLogEntry) {
        match entry {
            SessionLogEntry::Message {
                role: MessageRole::User,
                id,
                ..
            } => self.user_message(id.as_deref()),
            SessionLogEntry::TurnEnd { .. }
            | SessionLogEntry::Error { .. }
            | SessionLogEntry::Cancel { .. } => self.restart(),
            SessionLogEntry::Compress { .. } => self.compacted(),
            // A manual compaction's request and receipt sit around its
            // `Compress`. The live guard sees one compaction, which keeps
            // the record of results.
            SessionLogEntry::CompactRequest { .. } | SessionLogEntry::CompactResult { .. } => {
                self.restart_calls()
            }
            SessionLogEntry::Message {
                role: MessageRole::Assistant,
                content,
                timestamp,
                ..
            } => self.scan_reply(seq, *timestamp, ReplyText::from_saved(&content.to_text())),
            SessionLogEntry::ToolCalls {
                text,
                thought,
                calls,
                timestamp,
                ..
            } => {
                let reply = ReplyText::of_tool_calls(text, thought.as_deref());
                self.scan_reply(seq, *timestamp, reply);
                self.calls(seq, calls, *timestamp)
            }
            SessionLogEntry::ToolResults { results, .. } => self.results(results),
            _ => {}
        }
    }

    fn user_message(&mut self, id: Option<&str>) {
        if self.is_new_prompt(id) {
            self.restart();
        }
    }

    fn compacted(&mut self) {
        self.report.results.compactions += 1;
        self.guard.compacted();
        self.restart_round();
    }

    fn restart(&mut self) {
        self.guard.reset();
        self.restart_round();
    }

    // The count of identical calls starts over; the record of results stays.
    fn restart_calls(&mut self) {
        self.guard.restart_calls();
        self.restart_round();
    }

    fn restart_round(&mut self) {
        self.pending.clear();
        self.stopped = false;
    }

    // Whether a user-role entry is the user or a parent saying something
    // new, the only kind the live guard starts over for. A message compaction
    // kept and logged again is not, and neither is a note harnx added. An
    // entry without an id is from a log too old to tell, and counts as a
    // prompt, as it always did.
    fn is_new_prompt(&mut self, id: Option<&str>) -> bool {
        let Some(id) = id else {
            return true;
        };
        self.seen_messages.insert(id.to_string()) && !is_reserved_message_id(id)
    }

    // A round compaction kept is logged again under the ids it already had.
    fn relogged(&mut self, calls: &[ToolCall]) -> bool {
        let mut fresh = false;
        for id in calls.iter().filter_map(|call| call.id.as_ref()) {
            fresh |= self.seen_calls.insert(id.clone());
        }
        !fresh && calls.iter().any(|call| call.id.is_some())
    }

    // An entry without a timestamp takes the previous one, so a gap in the log
    // never makes calls look further apart than they were.
    fn now(&mut self, timestamp: Option<DateTime<Utc>>) -> DateTime<Utc> {
        let now = timestamp.or(self.clock).unwrap_or(DateTime::<Utc>::MIN_UTC);
        self.clock = Some(now);
        now
    }

    fn calls(&mut self, seq: u64, calls: &[ToolCall], timestamp: Option<DateTime<Utc>>) {
        if self.relogged(calls) {
            return;
        }
        let at = self.now(timestamp);
        self.report.tool_calls += calls.len();
        // One entry holds the calls of one model response.
        self.guard.begin_batch();
        for call in calls {
            self.decide(seq, at, call);
        }
    }

    // After a stop the turn is over, so its remaining calls are counted but
    // never decided.
    fn decide(&mut self, seq: u64, at: DateTime<Utc>, call: &ToolCall) {
        if self.stopped {
            return;
        }
        let verdict = self.guard.decide(call, at);
        let logged = LoggedCall {
            call: call.clone(),
            at,
            seq,
        };
        match verdict {
            ToolRepeatVerdict::Run => self.await_result(logged),
            ToolRepeatVerdict::Refuse(refusal) => {
                self.push(&logged, LoopCheckEventKind::Refusal, refusal.count, None)
            }
            ToolRepeatVerdict::Stop(terminal) => {
                let count = terminal.count.unwrap_or_default();
                self.push(&logged, LoopCheckEventKind::Stop, count, None);
                // The live guard runs no call of a stopped round, not even
                // those decided before the stop.
                self.pending.clear();
                self.stopped = true;
            }
        }
    }

    // A call without an id cannot be matched to its result, so the guard
    // never records it.
    fn await_result(&mut self, logged: LoggedCall) {
        if let Some(id) = logged.call.id.clone() {
            self.pending.insert(id, logged);
        }
    }

    fn results(&mut self, results: &[ToolOutput]) {
        let mut last = None;
        for result in results {
            let Some(logged) = result.id.as_ref().and_then(|id| self.pending.remove(id)) else {
                continue;
            };
            let Some((note, verdict, omitted)) = self.record(&logged, &result.output) else {
                continue;
            };
            // A live run sends one thing about a result: the pointer or the
            // repeated-result note when there is one, else the repeat note.
            let replaced = matches!(
                verdict,
                ResultVerdict::Pointer(_) | ResultVerdict::Reread(_) | ResultVerdict::Withheld(_)
            );
            if let Some(note) = note.filter(|_| !replaced) {
                self.push(&logged, LoopCheckEventKind::Note, note.count, None);
            }
            self.result_verdict(&logged, verdict, omitted);
            last = Some(logged);
        }
        let stop = self.guard.end_round();
        if let (Some(terminal), Some(logged)) = (stop, last) {
            let rounds = terminal.count.unwrap_or_default();
            self.push(&logged, LoopCheckEventKind::NoProgressStop, rounds, None);
            self.pending.clear();
            self.stopped = true;
        }
    }

    // Both guards' view of one stored result, and the size of the output
    // the tool returned (0 when it isn't needed). `None` for a call the
    // live guard refused or stopped: it never ran. A stored pointer says
    // which content the tool returned.
    fn record(
        &mut self,
        logged: &LoggedCall,
        stored: &Value,
    ) -> Option<(Option<RepeatNote>, ResultVerdict, usize)> {
        match tool_output(&logged.call.name, stored) {
            Some(output) => {
                let note = self.guard.record(&logged.call, &output, logged.at);
                let verdict = self.guard.record_result(&logged.call, &output);
                // Only a withheld read reports it, so only then is it worth
                // serializing a large output again.
                let omitted = match verdict {
                    ResultVerdict::Withheld(_) => fingerprint_sized(&output).1,
                    _ => 0,
                };
                Some((note, verdict, omitted))
            }
            None => {
                let omitted = stored_content(&logged.call.name, stored)?.raw_bytes;
                let (note, verdict) =
                    self.guard
                        .record_stored_pointer(&logged.call, stored, logged.at)?;
                Some((note, verdict, omitted))
            }
        }
    }

    // `omitted` is the size of the output the tool returned. A withheld
    // read counts it as left out: the live run stored the marker in its
    // place, and the marker's `raw_bytes` records the same size. The event
    // keeps the history content's size, the one the live marker's note
    // names; that size is also what the size threshold and matching use.
    fn result_verdict(&mut self, logged: &LoggedCall, verdict: ResultVerdict, omitted: usize) {
        let stats = &mut self.report.results;
        if verdict != ResultVerdict::Untracked {
            stats.tracked += 1;
        }
        match verdict {
            ResultVerdict::Untracked | ResultVerdict::Fresh => {}
            ResultVerdict::Changed => stats.changed += 1,
            ResultVerdict::Reread(earlier) => {
                stats.repeated += 1;
                stats.repeated_bytes += earlier.bytes;
                let kind = LoopCheckEventKind::RepeatedResult;
                self.push(logged, kind, 0, Some(earlier.bytes));
            }
            ResultVerdict::Pointer(earlier) => {
                stats.pointers += 1;
                stats.pointer_bytes += earlier.bytes;
                self.push(logged, LoopCheckEventKind::Pointer, 0, Some(earlier.bytes));
            }
            ResultVerdict::Withheld(earlier) => {
                stats.withheld += 1;
                stats.withheld_bytes += omitted;
                let kind = LoopCheckEventKind::WithheldHistory;
                self.push(logged, kind, 0, Some(earlier.bytes));
            }
        }
    }

    fn push(
        &mut self,
        logged: &LoggedCall,
        kind: LoopCheckEventKind,
        count: usize,
        bytes: Option<usize>,
    ) {
        self.report.events.push(LoopCheckEvent {
            seq: logged.seq,
            timestamp: (logged.at != DateTime::<Utc>::MIN_UTC).then_some(logged.at),
            kind,
            tool: logged.call.name.clone(),
            arguments: logged.call.arguments.clone(),
            count,
            bytes,
        });
    }

    /// Check a saved reply's thinking and answer the way the live output
    /// guard checks a stream. The rule keeps no state, so nothing resets.
    fn scan_reply(&mut self, seq: u64, timestamp: Option<DateTime<Utc>>, reply: ReplyText<'_>) {
        let channels = [
            (OutputChannel::Thinking, reply.thinking.unwrap_or_default()),
            (OutputChannel::Answer, reply.answer),
        ];
        for (channel, text) in channels {
            if let Some(tail) = detect_in_text(text) {
                self.report
                    .output_events
                    .push(OutputCheckEvent::new(seq, timestamp, channel, tail));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::loop_guard::{
        append_note, OutputChannel, RepeatNote, RepetitionStop, RepetitionTerminal,
    };
    use crate::message::{MessageContent, MessageRole};
    use crate::session::{CompactOutcome, SessionLogEntry, ToolOutput};
    use serde_json::json;

    fn at(secs: i64) -> Option<DateTime<Utc>> {
        DateTime::from_timestamp(1_800_000_000 + secs, 0)
    }

    fn user(text: &str) -> SessionLogEntry {
        SessionLogEntry::Message {
            id: None,
            role: MessageRole::User,
            content: MessageContent::Text(text.to_string()),
            timestamp: at(0),
            fence_token: None,
        }
    }

    fn calls(id: &str, timestamp: Option<DateTime<Utc>>) -> SessionLogEntry {
        SessionLogEntry::ToolCalls {
            text: String::new(),
            thought: None,
            calls: vec![ToolCall::new(
                "fs_read".into(),
                json!({"path": "a.rs", "offset": 70}),
                Some(id.to_string()),
                None,
            )],
            timestamp,
            fence_token: None,
        }
    }

    fn results(id: &str) -> SessionLogEntry {
        SessionLogEntry::ToolResults {
            handoff_selection: None,
            results: vec![ToolOutput {
                user_surfaces: Vec::new(),
                id: Some(id.to_string()),
                name: "fs_read".into(),
                output: json!("same"),
                markdown: None,
                content: vec![],
                switch_agent: None,
                coalesce_key: None,
            }],
            timestamp: None,
        }
    }

    /// A user prompt followed by `n` identical read rounds two seconds apart.
    fn looping_session(n: usize) -> Vec<(u64, SessionLogEntry)> {
        let mut entries = vec![user("fix it")];
        for i in 0..n {
            let id = format!("c{i}");
            entries.push(calls(&id, at(2 * i as i64)));
            entries.push(results(&id));
        }
        entries
            .into_iter()
            .enumerate()
            .map(|(seq, e)| (seq as u64, e))
            .collect()
    }

    #[test]
    fn a_loop_reports_notes_one_refusal_and_a_stop() {
        let report = check_session(&looping_session(20));
        assert_eq!(report.tool_calls, 20);
        assert_eq!(report.count(LoopCheckEventKind::Note), 3);
        assert_eq!(report.count(LoopCheckEventKind::Refusal), 1);
        assert_eq!(
            report.count(LoopCheckEventKind::Stop),
            1,
            "the replay skips to the next turn"
        );
        let stop = report
            .events
            .iter()
            .find(|e| e.kind == LoopCheckEventKind::Stop)
            .unwrap();
        assert_eq!(stop.tool, "fs_read");
        assert_eq!(stop.count, 4);
    }

    #[test]
    fn a_user_message_starts_the_count_over() {
        let mut entries = looping_session(4);
        entries.push((100, user("try again")));
        for i in 0..4 {
            let id = format!("d{i}");
            entries.push((101 + 2 * i, calls(&id, at(100 + i as i64))));
            entries.push((102 + 2 * i, results(&id)));
        }
        let report = check_session(&entries);
        assert_eq!(report.count(LoopCheckEventKind::Refusal), 0);
        assert_eq!(report.count(LoopCheckEventKind::Stop), 0);
    }

    #[test]
    fn entries_without_timestamps_take_the_previous_time() {
        let mut entries = vec![(0, user("go"))];
        for i in 0..6u64 {
            let id = format!("n{i}");
            let timestamp = if i == 0 { at(0) } else { None };
            entries.push((1 + 2 * i, calls(&id, timestamp)));
            entries.push((2 + 2 * i, results(&id)));
        }
        let report = check_session(&entries);
        assert_eq!(report.count(LoopCheckEventKind::Refusal), 1);
    }

    #[test]
    fn text_report_ends_with_a_summary_and_the_replay_limits() {
        let text = check_session(&looping_session(6)).render_text();
        assert!(text.contains("refused: fs_read"));
        assert!(text.contains("6 tool calls: 3 notes, 1 refusals, 1 stops."));
        // A session recorded with the guard on did not run its refused calls.
        assert!(text.contains(
            "0 large results over 0 compactions: 0 repeated from before a compaction (0B), \
             0 of them as pointers (0B left out), 0 withheld history reads (0B left out), 0 changed, 0 no-progress stops.\n"
        ));
        assert!(text.ends_with(
            "Replay limits: after a refusal the real session may have run the call and gone on, \
             so later events may differ from a live run; after a stop the replay skips to the \
             next turn; a response stopped for repeating itself was never saved, so only saved \
             replies are checked for repeated output; repeated results are judged as if the \
             agent could read earlier results back, and results inside a `bash` script are not \
             seen.\n"
        ));
    }

    fn push_entry(entries: &mut Vec<(u64, SessionLogEntry)>, entry: SessionLogEntry) {
        let seq = entries.last().map_or(0, |(seq, _)| seq + 1);
        entries.push((seq, entry));
    }

    /// Appends `n` identical read rounds two seconds apart, the first at
    /// `start`, or with no timestamps at all when `start` is `None`.
    fn push_rounds(
        entries: &mut Vec<(u64, SessionLogEntry)>,
        prefix: &str,
        n: usize,
        start: Option<i64>,
    ) {
        for i in 0..n {
            let id = format!("{prefix}{i}");
            let timestamp = start.and_then(|start| at(start + 2 * i as i64));
            push_entry(entries, calls(&id, timestamp));
            push_entry(entries, results(&id));
        }
    }

    /// Every entry after which a live turn starts its tool rounds afresh.
    fn round_boundaries() -> Vec<SessionLogEntry> {
        vec![
            user("go on"),
            SessionLogEntry::TurnEnd {
                context_tokens: None,
                through_seq: 0,
                fence_token: 0,
                timestamp: None,
                usage: None,
            },
            SessionLogEntry::Error {
                message: "worker failed".into(),
                fence_token: 0,
                timestamp: None,
            },
            SessionLogEntry::cancel_request("cancel-1".into(), "tester".into()),
            SessionLogEntry::Compress {
                prompt: "summarize".into(),
            },
            SessionLogEntry::compact_request("compact-1", None),
            SessionLogEntry::compact_result("compact-1", CompactOutcome::Compacted),
        ]
    }

    #[test]
    fn a_stop_ends_only_the_turn_it_happened_in() {
        for boundary in round_boundaries() {
            let mut entries = looping_session(20);
            push_entry(&mut entries, boundary.clone());
            push_rounds(&mut entries, "next", 20, Some(200));
            let report = check_session(&entries);
            let counts = (
                report.tool_calls,
                report.count(LoopCheckEventKind::Note),
                report.count(LoopCheckEventKind::Refusal),
                report.count(LoopCheckEventKind::Stop),
            );
            assert_eq!(counts, (40, 6, 2, 2), "after {boundary:?}");
        }
    }

    fn read_of(id: &str, path: &str) -> ToolCall {
        ToolCall::new(
            "fs_read".into(),
            json!({"path": path}),
            Some(id.to_string()),
            None,
        )
    }

    /// One model response requesting `calls` at `timestamp`.
    fn response(calls: Vec<ToolCall>, timestamp: Option<DateTime<Utc>>) -> SessionLogEntry {
        SessionLogEntry::ToolCalls {
            text: String::new(),
            thought: None,
            calls,
            timestamp,
            fence_token: None,
        }
    }

    /// The stored results of `fs_read` calls, by call id.
    fn outputs(results: Vec<(&str, Value)>) -> SessionLogEntry {
        SessionLogEntry::ToolResults {
            handoff_selection: None,
            results: results
                .into_iter()
                .map(|(id, output)| ToolOutput {
                    user_surfaces: Vec::new(),
                    id: Some(id.to_string()),
                    name: "fs_read".into(),
                    output,
                    markdown: None,
                    content: vec![],
                    switch_agent: None,
                    coalesce_key: None,
                })
                .collect(),
            timestamp: None,
        }
    }

    /// Appends one response asking for `calls` at `secs`, and their stored
    /// results.
    fn push_response(
        entries: &mut Vec<(u64, SessionLogEntry)>,
        calls: Vec<ToolCall>,
        secs: i64,
        stored: Vec<(&str, Value)>,
    ) {
        push_entry(entries, response(calls, at(secs)));
        push_entry(entries, outputs(stored));
    }

    /// Appends one response reading a.rs as call `id` at `secs`, and the
    /// call's stored `output`.
    fn push_read(entries: &mut Vec<(u64, SessionLogEntry)>, id: &str, secs: i64, output: Value) {
        push_response(entries, vec![read_of(id, "a.rs")], secs, vec![(id, output)]);
    }

    fn kinds(report: &LoopCheckReport) -> Vec<LoopCheckEventKind> {
        report.events.iter().map(|event| event.kind).collect()
    }

    /// The result the live guard stores for a call it refused, as
    /// `screen_round` in harnx-runtime's `tool_loop_guard.rs` builds it.
    fn refused_output() -> Value {
        let refusal = crate::loop_guard::Refusal {
            tool: "fs_read".into(),
            count: 4,
            retry_after: at(600).unwrap(),
        };
        json!({"is_error": true, "error": refusal.message(), "loop_guard": "refused"})
    }

    /// The result the live guard stores for each call of a stopped round, as
    /// `stopped_output` in harnx-runtime's `tool_loop_guard.rs` builds it.
    fn stopped_output() -> Value {
        let terminal = RepetitionTerminal::tool_calls("fs_read", 4);
        json!({
            "is_error": true,
            "error": format!("harnx ended the turn: {}.", terminal.reason()),
            "loop_guard": "stopped",
        })
    }

    /// The log of a turn the live guard stopped: notes on the 2nd to 4th
    /// results, then a refused call, a stopped call and the turn's error.
    fn guarded_session() -> Vec<(u64, SessionLogEntry)> {
        let body = json!({"content": [{"type": "text", "text": "70: fn x() {}"}]});
        let mut entries = vec![(0, user("fix it"))];
        for i in 0..4 {
            let mut output = body.clone();
            if i > 0 {
                append_note(&mut output, &RepeatNote { count: i + 1 }.text());
            }
            push_read(&mut entries, &format!("c{i}"), 2 * i as i64, output);
        }
        push_read(&mut entries, "c4", 8, refused_output());
        push_read(&mut entries, "c5", 10, stopped_output());
        let stop = RepetitionStop(RepetitionTerminal::tool_calls("fs_read", 4));
        push_entry(
            &mut entries,
            SessionLogEntry::Error {
                message: stop.to_string(),
                fence_token: 0,
                timestamp: None,
            },
        );
        entries
    }

    #[test]
    fn a_session_recorded_with_the_guard_on_reports_what_the_guard_did() {
        let report = check_session(&guarded_session());
        let events: Vec<_> = report
            .events
            .iter()
            .map(|event| (event.kind, event.count))
            .collect();
        use LoopCheckEventKind::{Note, Refusal, Stop};
        assert_eq!(
            events,
            [(Note, 2), (Note, 3), (Note, 4), (Refusal, 4), (Stop, 4)]
        );
    }

    #[test]
    fn results_of_refused_or_stopped_calls_are_never_counted() {
        // At a window edge the replay can run a call the live guard refused.
        // Its stored result is harnx's refusal, not the tool's output, so
        // counting it would report notes the live run never gave.
        let mut entries = vec![(0, user("go"))];
        let stored = [
            refused_output(),
            refused_output(),
            stopped_output(),
            stopped_output(),
        ];
        for (i, output) in stored.into_iter().enumerate() {
            push_read(&mut entries, &format!("r{i}"), 2 * i as i64, output);
        }
        assert_eq!(check_session(&entries).events, []);
    }

    #[test]
    fn a_stop_drops_the_calls_decided_before_it_in_its_response() {
        use LoopCheckEventKind::{Note, Refusal, Stop};
        let mut entries = vec![(0, user("go"))];
        let x0 = vec![read_of("x0", "x.rs")];
        push_response(&mut entries, x0, 0, vec![("x0", json!("x"))]);
        for i in 0..4 {
            push_read(&mut entries, &format!("a{i}"), 1 + i, json!("a"));
        }
        // Two refusals of a.rs, each followed by a call whose result changes.
        for i in 0..2 {
            push_read(&mut entries, &format!("a{}", 4 + i), 10 + 2 * i, json!("a"));
            let other = format!("t{i}");
            let calls = vec![read_of(&other, "t.rs")];
            push_response(&mut entries, calls, 11 + 2 * i, vec![(&other, json!(i))]);
        }
        // x.rs is decided before the third refusal of a.rs stops the turn,
        // but the live guard runs no call of a stopped round.
        let both = vec![read_of("x1", "x.rs"), read_of("a6", "a.rs")];
        let stored = vec![("x1", json!("x")), ("a6", json!("a"))];
        push_response(&mut entries, both, 20, stored);
        assert_eq!(
            kinds(&check_session(&entries)),
            [Note, Note, Note, Refusal, Refusal, Stop]
        );
    }

    #[test]
    fn refusals_within_one_response_are_not_in_a_row() {
        use LoopCheckEventKind::{Note, Refusal, Stop};
        let mut entries = vec![(0, user("go"))];
        for i in 0..4 {
            let (a, b) = (format!("a{i}"), format!("b{i}"));
            let calls = vec![read_of(&a, "a.rs"), read_of(&b, "b.rs")];
            push_entry(&mut entries, response(calls, at(2 * i)));
            push_entry(
                &mut entries,
                outputs(vec![(&a, json!("a")), (&b, json!("b"))]),
            );
        }
        // Both again in one response, before the model saw a refusal, then
        // one of them in the next response.
        let both = vec![read_of("a4", "a.rs"), read_of("b4", "b.rs")];
        push_entry(&mut entries, response(both, at(8)));
        push_entry(&mut entries, response(vec![read_of("b5", "b.rs")], at(10)));
        assert_eq!(
            kinds(&check_session(&entries)),
            [Note, Note, Note, Note, Note, Note, Refusal, Refusal, Stop]
        );
    }

    #[test]
    fn a_call_that_ran_after_a_refusal_in_its_response_does_not_forgive_it() {
        use LoopCheckEventKind::{Note, Refusal, Stop};
        let mut entries = vec![(0, user("go"))];
        for i in 0..4 {
            push_read(&mut entries, &format!("a{i}"), 2 * i, json!("a"));
        }
        // The refused call is followed by one that ran in the same response.
        let calls = vec![read_of("a4", "a.rs"), read_of("t0", "t.rs")];
        let stored = vec![("a4", refused_output()), ("t0", json!("t"))];
        push_response(&mut entries, calls, 8, stored);
        push_read(&mut entries, "a5", 10, json!("a"));
        assert_eq!(
            kinds(&check_session(&entries)),
            [Note, Note, Note, Refusal, Stop]
        );
    }

    #[test]
    fn json_report_uses_snake_case_kinds_and_rfc3339_times() {
        let json = serde_json::to_value(check_session(&looping_session(6))).unwrap();
        let kinds: Vec<&str> = json["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|event| event["kind"].as_str().unwrap())
            .collect();
        assert_eq!(json["tool_calls"], 6);
        assert_eq!(kinds, ["note", "note", "note", "refusal", "stop"]);
        assert_eq!(
            json["events"][3],
            json!({
                "seq": 9,
                "timestamp": "2027-01-15T08:00:08Z",
                "kind": "refusal",
                "tool": "fs_read",
                "arguments": {"path": "a.rs", "offset": 70},
                "count": 4,
            })
        );
    }

    #[test]
    fn text_report_lists_each_event_with_its_utc_time_and_count() {
        let text = check_session(&looping_session(6)).render_text();
        let args = json!({"path": "a.rs", "offset": 70});
        assert_eq!(
            text.lines().take(5).collect::<Vec<_>>(),
            [
                format!("seq 3 2027-01-15 08:00:02 note: fs_read {args} (2 identical)"),
                format!("seq 5 2027-01-15 08:00:04 note: fs_read {args} (3 identical)"),
                format!("seq 7 2027-01-15 08:00:06 note: fs_read {args} (4 identical)"),
                format!("seq 9 2027-01-15 08:00:08 refused: fs_read {args} (4 identical)"),
                format!("seq 11 2027-01-15 08:00:10 turn stopped: fs_read {args} (4 identical)"),
            ]
        );
    }

    #[test]
    fn a_timed_call_after_untimed_ones_still_counts_them() {
        let mut entries = vec![(0, user("go"))];
        push_rounds(&mut entries, "a", 1, Some(0));
        push_rounds(&mut entries, "b", 3, None);
        push_rounds(&mut entries, "c", 1, Some(10));
        let report = check_session(&entries);
        assert_eq!(report.count(LoopCheckEventKind::Refusal), 1);
    }

    #[test]
    fn a_log_without_timestamps_reports_unknown_times() {
        let mut entries = vec![(0, user("go"))];
        push_rounds(&mut entries, "u", 5, None);
        let report = check_session(&entries);
        assert_eq!(report.count(LoopCheckEventKind::Refusal), 1);
        assert!(report.events.iter().all(|event| event.timestamp.is_none()));
        assert!(report.render_text().contains("seq 9 - refused: fs_read"));
    }

    #[test]
    fn text_report_shortens_long_arguments() {
        let report = LoopCheckReport {
            tool_calls: 1,
            events: vec![LoopCheckEvent {
                seq: 7,
                timestamp: None,
                kind: LoopCheckEventKind::Note,
                tool: "fs_read".into(),
                arguments: json!({"path": "x".repeat(500)}),
                count: 2,
                bytes: None,
            }],
            ..Default::default()
        };
        let shown: String = json!({"path": "x".repeat(500)})
            .to_string()
            .chars()
            .take(120)
            .collect();
        assert_eq!(
            report.render_text().lines().next(),
            Some(format!("seq 7 - note: fs_read {shown} (2 identical)").as_str())
        );
    }

    fn assistant(secs: i64, text: impl Into<String>) -> SessionLogEntry {
        SessionLogEntry::Message {
            id: None,
            role: MessageRole::Assistant,
            content: MessageContent::Text(text.into()),
            timestamp: at(secs),
            fence_token: None,
        }
    }

    #[test]
    fn a_repeating_answer_or_thinking_is_reported() {
        let entries: Vec<(u64, SessionLogEntry)> = vec![
            (0, user("go")),
            (
                1,
                SessionLogEntry::ToolCalls {
                    text: String::new(),
                    thought: Some("Let me check. ".repeat(300)),
                    calls: vec![],
                    timestamp: at(1),
                    fence_token: None,
                },
            ),
            // A saved reply keeps its reasoning inline, before the answer.
            (
                2,
                assistant(
                    2,
                    format!(
                        "<think>\nPlanning.\n</think>\nStart. {}",
                        "again ".repeat(600)
                    ),
                ),
            ),
            (3, assistant(3, "A normal final answer.")),
            (
                4,
                assistant(
                    4,
                    format!("<think>\n{}\n</think>\nDone.", "hmm ".repeat(700)),
                ),
            ),
        ];
        let report = check_session(&entries);
        let found: Vec<(u64, OutputChannel)> = report
            .output_events
            .iter()
            .map(|event| (event.seq, event.channel))
            .collect();
        assert_eq!(
            found,
            [
                (1, OutputChannel::Thinking),
                (2, OutputChannel::Answer),
                (4, OutputChannel::Thinking),
            ]
        );
        assert_eq!(report.output_events[1].unit_len, 6);
        assert_eq!(report.output_events[1].at_char, 2_048);
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["output_events"][1]["channel"], "answer");
        let text = report.render_text();
        assert!(text.contains("seq 2 2027-01-15 08:00:02 repeated answer: "));
        assert!(text.contains("3 repeated outputs (1 answer, 2 thinking)."));
    }

    #[test]
    fn a_tool_call_reply_is_split_the_way_a_message_is() {
        // Saved with no thought of its own, the reply keeps its reasoning
        // inline, so the loop sits in the middle of the text, not at its end.
        let inline = SessionLogEntry::ToolCalls {
            text: format!("<think>\n{}\n</think>\nanswer", "hmm ".repeat(700)),
            thought: None,
            calls: vec![],
            timestamp: at(1),
            fence_token: None,
        };
        // A thought saved apart is the thinking as it is, and the text is the
        // answer.
        let apart = SessionLogEntry::ToolCalls {
            text: "again ".repeat(600),
            thought: Some("Planning.".into()),
            calls: vec![],
            timestamp: at(2),
            fence_token: None,
        };
        let report = check_session(&[(0, user("go")), (1, inline), (2, apart)]);
        let found: Vec<(u64, OutputChannel)> = report
            .output_events
            .iter()
            .map(|event| (event.seq, event.channel))
            .collect();
        assert_eq!(
            found,
            [(1, OutputChannel::Thinking), (2, OutputChannel::Answer)]
        );
    }

    #[test]
    fn ordinary_replies_report_no_output_events() {
        let varied: String = (0..300).map(|i| format!("line {i} is new\n")).collect();
        let entries = vec![
            (0, user("go")),
            (1, assistant(1, "fine")),
            (2, assistant(2, &varied)),
        ];
        let report = check_session(&entries);
        assert!(report.output_events.is_empty());
        assert!(report
            .render_text()
            .contains("0 repeated outputs (0 answer, 0 thinking)."));
    }
    fn prompt(id: &str) -> SessionLogEntry {
        SessionLogEntry::Message {
            id: Some(id.to_string()),
            role: MessageRole::User,
            content: MessageContent::Text("research it".to_string()),
            timestamp: at(0),
            fence_token: None,
        }
    }

    /// A source large enough for the result guard to track.
    fn source(seed: &str) -> Value {
        let text = seed.repeat(crate::loop_guard::RESULT_REPEAT_MIN_BYTES);
        json!({"content": [{"type": "text", "text": text}]})
    }

    fn compress() -> SessionLogEntry {
        SessionLogEntry::Compress {
            prompt: "summary".into(),
        }
    }

    /// A turn that reads the same source again after each of two compactions,
    /// then keeps asking. `stored` is what the log holds for the reads after
    /// the second compaction.
    fn research_loop(stored: impl Fn(&str) -> Value) -> Vec<(u64, SessionLogEntry)> {
        let mut entries = vec![(0, prompt("u1"))];
        push_read(&mut entries, "c1", 0, source("a"));
        push_entry(&mut entries, compress());
        // Compaction logs what it keeps again: the prompt and the last round.
        push_entry(&mut entries, prompt("u1"));
        push_read(&mut entries, "c1", 0, source("a"));
        push_read(&mut entries, "c2", 700, source("a"));
        push_entry(&mut entries, compress());
        for (i, id) in ["c3", "c4", "c5", "c6", "c7"].into_iter().enumerate() {
            push_read(&mut entries, id, 1400 + 700 * i as i64, stored(id));
        }
        entries
    }

    #[test]
    fn a_source_read_again_after_each_compaction_becomes_a_pointer_and_then_a_stop() {
        let report = check_session(&research_loop(|_| source("a")));
        assert_eq!(
            kinds(&report),
            [
                LoopCheckEventKind::RepeatedResult,
                // The first pointer tells the model where the body is.
                LoopCheckEventKind::Pointer,
                LoopCheckEventKind::Pointer,
                LoopCheckEventKind::Pointer,
                LoopCheckEventKind::Pointer,
                LoopCheckEventKind::NoProgressStop,
            ]
        );
        // The re-logged round is not a second call, and nothing after the
        // stop is judged.
        assert_eq!(report.tool_calls, 7);
        let bytes = report.events[0].bytes.unwrap();
        assert_eq!(
            report.results,
            ResultStats {
                compactions: 2,
                tracked: 6,
                repeated: 1,
                repeated_bytes: bytes,
                pointers: 4,
                pointer_bytes: 4 * bytes,
                withheld: 0,
                withheld_bytes: 0,
                changed: 0,
            }
        );
        let text = report.render_text();
        assert!(text.contains("pointer: fs_read"), "{text}");
        assert!(
            text.contains("(3 responses in a row only asked again for results already pointed to or withheld)"),
            "{text}"
        );
        assert!(
            text.contains("6 large results over 2 compactions: 5 repeated"),
            "{text}"
        );
    }

    #[test]
    fn a_log_that_already_holds_pointers_replays_the_same_way() {
        let plain = check_session(&research_loop(|_| source("a")));
        let earlier = crate::loop_guard::EarlierResult {
            call_id: Some("c2".into()),
            tool: "fs_read".into(),
            bytes: plain.events[0].bytes.unwrap(),
            sha256: crate::loop_guard::digest::to_hex(
                &crate::loop_guard::digest::fingerprint_sized(&source("a")).0,
            ),
        };
        let guarded = check_session(&research_loop(|_| {
            earlier.pointer_output(&source("a"), Some(7))
        }));
        assert_eq!(kinds(&guarded), kinds(&plain));
        assert_eq!(guarded.results, plain.results);
    }

    #[test]
    fn a_changed_source_and_a_new_prompt_are_not_repeats() {
        let mut entries = vec![(0, prompt("u1"))];
        push_read(&mut entries, "c1", 0, source("a"));
        push_entry(&mut entries, compress());
        push_read(&mut entries, "c2", 700, source("b"));
        // A note harnx adds mid-turn is not a new instruction.
        push_entry(
            &mut entries,
            prompt(&crate::runtime_note::new_runtime_note_message_id()),
        );
        push_read(&mut entries, "c3", 1400, source("a"));
        push_entry(&mut entries, compress());
        push_entry(&mut entries, prompt("u2"));
        push_read(&mut entries, "c4", 2100, source("a"));
        let report = check_session(&entries);
        assert_eq!(kinds(&report), [LoopCheckEventKind::RepeatedResult]);
        assert_eq!(report.events[0].seq, 7);
        assert_eq!(report.results.changed, 1);
        assert_eq!(report.results.tracked, 4);
    }
    #[test]
    fn a_manual_compaction_keeps_the_record_of_results() {
        let mut entries = vec![(0, prompt("u1"))];
        push_read(&mut entries, "c1", 0, source("a"));
        push_entry(&mut entries, SessionLogEntry::compact_request("m1", None));
        push_entry(&mut entries, compress());
        push_entry(
            &mut entries,
            SessionLogEntry::compact_result("m1", CompactOutcome::Compacted),
        );
        push_read(&mut entries, "c2", 700, source("a"));
        let report = check_session(&entries);
        assert_eq!(kinds(&report), [LoopCheckEventKind::RepeatedResult]);
        assert_eq!(report.results.compactions, 1);
    }

    #[test]
    fn a_runtime_note_does_not_start_the_count_of_identical_calls_over() {
        let mut entries = vec![(0, prompt("u1"))];
        push_rounds(&mut entries, "before", 3, Some(0));
        // The live guard never sees a note harnx adds as a message.
        let note = prompt(&crate::runtime_note::new_runtime_note_message_id());
        push_entry(&mut entries, note);
        push_rounds(&mut entries, "after", 3, Some(6));
        let report = check_session(&entries);
        assert_eq!(report.count(LoopCheckEventKind::Refusal), 1);
        assert_eq!(report.count(LoopCheckEventKind::Stop), 1);
    }

    #[test]
    fn a_pointer_replaces_the_repeat_note_and_still_counts_as_an_execution() {
        let print = crate::loop_guard::digest::fingerprint_sized(&source("a"));
        let earlier = crate::loop_guard::EarlierResult {
            call_id: Some("c2".into()),
            tool: "fs_read".into(),
            bytes: print.1,
            sha256: crate::loop_guard::digest::to_hex(&print.0),
        };
        // The log of a guarded turn: after the second compaction every read
        // of a.rs is stored as a pointer, and a small read of another file
        // sits between them, so no three responses in a row are only pointers.
        let mut entries = vec![(0, prompt("u1"))];
        push_read(&mut entries, "c1", 0, source("a"));
        push_entry(&mut entries, compress());
        push_read(&mut entries, "c2", 10, source("a"));
        push_entry(&mut entries, compress());
        for i in 0..6i64 {
            let id = format!("p{i}");
            push_read(
                &mut entries,
                &id,
                20 + 4 * i,
                earlier.pointer_output(&source("a"), None),
            );
            let other = format!("o{i}");
            push_response(
                &mut entries,
                vec![read_of(&other, &format!("b{i}.rs"))],
                22 + 4 * i,
                vec![(&other, json!("small"))],
            );
        }
        let report = check_session(&entries);
        // The pointers carry no repeat note, as live, but each is an
        // execution of the same call with the same result, so the fifth and
        // sixth are refused. Another call ran between them, so the second
        // refusal does not end the turn.
        assert_eq!(report.count(LoopCheckEventKind::Note), 0);
        assert_eq!(report.count(LoopCheckEventKind::Pointer), 4);
        assert_eq!(report.count(LoopCheckEventKind::Refusal), 2);
        assert_eq!(report.count(LoopCheckEventKind::Stop), 0);
        assert_eq!(report.count(LoopCheckEventKind::NoProgressStop), 0);
    }

    /// The pointer's read form of the history tool: its scan window is open.
    fn history_read(id: &str) -> ToolCall {
        ToolCall::new(
            crate::loop_guard::HISTORY_TOOL.into(),
            crate::loop_guard::read_arguments(Some(3), Some("c1")),
            Some(id.to_string()),
            None,
        )
    }

    /// A history page as the provider returns it: the same rows whatever
    /// `scanned_through` says.
    fn history_page(scanned_through: u64) -> Value {
        let payload = json!({
            "events": [{"index": 3, "type": "tool_results", "text": "h".repeat(9_000)}],
            "truncated": false,
            "next_index": null,
            "scanned_through": scanned_through,
            "effective_index_max": scanned_through,
        });
        json!({
            "content": [{"type": "text", "text": payload.to_string()}],
            "structuredContent": payload,
        })
    }

    /// A turn that reads a source and a history page after each of two
    /// compactions, then keeps asking for both. `guarded` stores what the
    /// live guard put in the log: the re-read note, then pointers to the
    /// source and withheld markers for the history page.
    fn history_loop(guarded: bool) -> Vec<(u64, SessionLogEntry)> {
        use crate::loop_guard::digest::{fingerprint_sized, to_hex};
        use crate::loop_guard::history_read::history_fingerprint;
        let source_print = fingerprint_sized(&source("a"));
        let pointer = crate::loop_guard::EarlierResult {
            call_id: Some("s2".into()),
            tool: "fs_read".into(),
            bytes: source_print.1,
            sha256: to_hex(&source_print.0),
        };
        let history_print = history_fingerprint(&history_page(0));
        let withheld = crate::loop_guard::EarlierResult {
            call_id: Some("h2".into()),
            tool: crate::loop_guard::HISTORY_TOOL.into(),
            bytes: history_print.1,
            sha256: to_hex(&history_print.0),
        };
        let mut seq_time = 0;
        let mut entries = vec![(0, prompt("u1"))];
        let mut respond = |entries: &mut Vec<(u64, SessionLogEntry)>, round: &[(&str, Value)]| {
            seq_time += 700;
            let calls = round
                .iter()
                .map(|(id, _)| match id.as_bytes()[0] {
                    b'h' => history_read(id),
                    _ => read_of(id, "a.rs"),
                })
                .collect();
            push_response(entries, calls, seq_time, round.to_vec());
        };
        respond(
            &mut entries,
            &[("s1", source("a")), ("h1", history_page(10))],
        );
        push_entry(&mut entries, compress());
        let mut reread = history_page(20);
        if guarded {
            let note = withheld.reread_note(Some(4), true);
            append_note(&mut reread, &note);
        }
        respond(&mut entries, &[("s2", source("a")), ("h2", reread)]);
        push_entry(&mut entries, compress());
        let stored_source = |_: u64| {
            if guarded {
                pointer.pointer_output(&source("a"), Some(5))
            } else {
                source("a")
            }
        };
        let stored_history = |scanned: u64| {
            if guarded {
                withheld.withheld_output(&history_page(scanned))
            } else {
                history_page(scanned)
            }
        };
        // First pointer and first withholding: new to the model.
        respond(
            &mut entries,
            &[("s3", stored_source(0)), ("h3", stored_history(30))],
        );
        respond(&mut entries, &[("s4", stored_source(0))]);
        respond(&mut entries, &[("h5", stored_history(50))]);
        respond(
            &mut entries,
            &[("s6", stored_source(0)), ("h6", stored_history(60))],
        );
        // After the stop: never judged.
        respond(&mut entries, &[("h7", stored_history(70))]);
        entries
    }

    #[test]
    fn withheld_history_reads_and_old_pointers_replay_the_same_way() {
        let plain = check_session(&history_loop(false));
        use LoopCheckEventKind::{NoProgressStop, Pointer, RepeatedResult, WithheldHistory};
        assert_eq!(
            kinds(&plain),
            [
                RepeatedResult,
                RepeatedResult,
                Pointer,
                WithheldHistory,
                Pointer,
                WithheldHistory,
                Pointer,
                WithheldHistory,
                NoProgressStop,
            ]
        );
        let stop = plain.events.last().unwrap();
        assert_eq!(stop.count, crate::loop_guard::POINTER_ROUNDS_BEFORE_STOP);
        assert_eq!(plain.results.withheld, 3);
        assert_eq!(plain.results.pointers, 3);
        // Left out is the output the tool returned, which the live run
        // replaced with the marker; the event names the history content's
        // size, as the marker's note does. The two differ: the envelope is
        // escaped inside its text block and carries a script copy.
        let raw = crate::loop_guard::digest::fingerprint_sized(&history_page(30)).1;
        let content = crate::loop_guard::history_read::history_fingerprint(&history_page(30)).1;
        assert_ne!(raw, content);
        assert_eq!(plain.results.withheld_bytes, 3 * raw);
        assert!(plain
            .events
            .iter()
            .filter(|e| e.kind == WithheldHistory)
            .all(|e| e.bytes == Some(content)));
        let summary = format!(
            "3 of them as pointers (24.1KB left out), 3 withheld history reads ({} left out)",
            format_size(3 * raw)
        );
        assert!(
            plain.render_text().contains(&summary),
            "{}",
            plain.render_text()
        );

        // A log of the live run reports the same: each marker's raw_bytes.
        let guarded = check_session(&history_loop(true));
        assert_eq!(kinds(&guarded), kinds(&plain));
        assert_eq!(
            guarded.events.iter().map(|e| e.seq).collect::<Vec<_>>(),
            plain.events.iter().map(|e| e.seq).collect::<Vec<_>>()
        );
        assert_eq!(guarded.results, plain.results);
    }

    /// Five identical unpinned history reads two seconds apart whose stored
    /// outputs are `stored(i)`.
    fn repeated_history_reads(stored: impl Fn(u64) -> Value) -> Vec<(u64, SessionLogEntry)> {
        let mut entries = vec![(0, prompt("u1"))];
        for i in 0..5u64 {
            let id = format!("h{i}");
            let call = history_read(&id);
            push_response(
                &mut entries,
                vec![call],
                2 * i as i64,
                vec![(&id, stored(i))],
            );
        }
        entries
    }

    #[test]
    fn the_call_guard_still_sees_drifting_history_reads_as_different_results() {
        // Live: the call guard is fed the raw output, as before.
        let mut live = ToolRepeatGuard::default();
        let call = history_read("h");
        for i in 0..5u64 {
            let now = at(2 * i as i64).unwrap();
            assert_eq!(live.decide(&call, now), ToolRepeatVerdict::Run, "read {i}");
            live.record(&call, &history_page(10 + i), now);
        }
        // Replay agrees.
        let drifting = check_session(&repeated_history_reads(|i| history_page(10 + i)));
        assert_eq!(drifting.count(LoopCheckEventKind::Refusal), 0);
        assert_eq!(drifting.count(LoopCheckEventKind::Note), 0);
        // Byte-identical outputs are still refused, as before.
        let identical = check_session(&repeated_history_reads(|_| history_page(10)));
        assert_eq!(identical.count(LoopCheckEventKind::Refusal), 1);
    }

    #[test]
    fn a_withheld_marker_gives_the_call_guard_its_raw_digest() {
        use crate::loop_guard::history_read::stored_content;
        let print = crate::loop_guard::history_read::history_fingerprint(&history_page(0));
        let withheld = crate::loop_guard::EarlierResult {
            call_id: Some("h0".into()),
            tool: crate::loop_guard::HISTORY_TOOL.into(),
            bytes: print.1,
            sha256: crate::loop_guard::digest::to_hex(&print.0),
        };
        let marker = |scanned: u64| withheld.withheld_output(&history_page(scanned));
        // Drifting raw outputs share one history digest but not a raw one.
        let (first, second) = (marker(10), marker(11));
        let (first, second) = (
            stored_content(crate::loop_guard::HISTORY_TOOL, &first).unwrap(),
            stored_content(crate::loop_guard::HISTORY_TOOL, &second).unwrap(),
        );
        assert_eq!(first.content, second.content);
        assert_ne!(first.raw, second.raw);

        // The call guard saw different raw outputs, so it never refused.
        let drifting = check_session(&repeated_history_reads(|i| marker(10 + i)));
        assert_eq!(drifting.count(LoopCheckEventKind::Refusal), 0);
        assert_eq!(drifting.count(LoopCheckEventKind::Note), 0);
        // The same raw output five times inside the window is refused.
        let identical = check_session(&repeated_history_reads(|_| marker(10)));
        assert_eq!(identical.count(LoopCheckEventKind::Refusal), 1);
    }

    #[test]
    fn a_withheld_shaped_result_from_an_ordinary_tool_is_its_own_output() {
        let print = crate::loop_guard::history_read::history_fingerprint(&history_page(0));
        let forged = crate::loop_guard::EarlierResult {
            call_id: Some("h0".into()),
            tool: crate::loop_guard::HISTORY_TOOL.into(),
            bytes: print.1,
            sha256: crate::loop_guard::digest::to_hex(&print.0),
        }
        .withheld_output(&history_page(10));
        // Live: the guard hashes what fs_read returned like any output, so
        // the fifth identical call with the identical result is refused.
        let mut live = ToolRepeatGuard::default();
        let call = read_of("r", "a.rs");
        let mut decisions = Vec::new();
        for i in 0..5u64 {
            let now = at(2 * i as i64).unwrap();
            live.begin_batch();
            let verdict = live.decide(&call, now);
            if verdict == ToolRepeatVerdict::Run {
                live.record(&call, &forged, now);
            }
            decisions.push(verdict);
        }
        assert!(matches!(decisions[4], ToolRepeatVerdict::Refuse(_)));
        assert!(decisions[..4].iter().all(|v| *v == ToolRepeatVerdict::Run));

        // Replay: five identical reads whose stored output is that marker.
        let mut entries = vec![(0, prompt("u1"))];
        for i in 0..5u64 {
            let id = format!("r{i}");
            push_response(
                &mut entries,
                vec![read_of(&id, "a.rs")],
                2 * i as i64,
                vec![(&id, forged.clone())],
            );
        }
        let report = check_session(&entries);
        assert_eq!(kinds(&report).last(), Some(&LoopCheckEventKind::Refusal));
        assert_eq!(report.count(LoopCheckEventKind::Refusal), 1);
        let refusal = report
            .events
            .iter()
            .find(|e| e.kind == LoopCheckEventKind::Refusal)
            .unwrap();
        assert_eq!(refusal.seq, entries[9].0, "the fifth call");
        // It is never decoded as a withheld history read.
        assert_eq!(report.count(LoopCheckEventKind::WithheldHistory), 0);
        assert_eq!(report.results.withheld, 0);
    }
}
