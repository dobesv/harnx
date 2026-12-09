//! `view: "body"`: one earlier tool result as plain text, found by
//! `call_id`, with grep + context, line paging and byte paging.
//!
//! The body is what the tool returned for the model ([`tool_result_body`]),
//! and line numbers refer to it, not to the YAML the ordinary history read
//! shows. The response is that text in `content[0].text`, plus
//! `structuredContent` for scripts, and the whole response is fitted to the
//! read's budget. Every continuation it offers is a complete argument
//! object that can be sent back unchanged.

use super::budget::HistoryBudget;
use crate::config::session::replay::assembly::classify;
use crate::config::session::replay::ordering::{Action, Ordering};
use crate::nats_worker::session_read::LoadedWindow;
use harnx_core::session::{SessionLogEntry, ToolOutput};
use harnx_core::tool::ToolCall;
use serde_json::{json, Map, Value};

mod args;
mod bytes;
mod extract;
mod grep;
mod page;
mod round;
mod text;
use args::Selector;
pub(crate) use args::{properties, reject_outside_body, requested, MAX_BODY_LIMIT};
pub(crate) use extract::{strip_data_urls, tool_result_body};
use round::open_round;
pub(crate) use round::{replay_round, RoundCheck};

/// One validated body request.
#[derive(Debug)]
pub(crate) struct BodyRead {
    call_id: String,
    /// The caller's arguments without nulls, for a scanning continuation
    /// that repeats them with a later `index_min`.
    arguments: Map<String, Value>,
    /// `max_output_bytes` as supplied, repeated in every continuation.
    supplied_max: Option<u64>,
    selector: Selector,
    /// The calls entry of a round an earlier scan left open, as
    /// `open_round` carried it: it stands in for the entry before the window.
    open_round: Option<(u64, SessionLogEntry)>,
    /// The read's `index_min`: an `open_round` must still be open there.
    index_min: Option<u64>,
    /// Whether replay skips system messages in this session (it does when
    /// the session has agent instructions), so they don't close a round.
    ignore_system: bool,
}

impl BodyRead {
    /// Pair id-less results as replay does for a session whose agent
    /// instructions are `nonempty` or not. Defaults to not, where a system
    /// message closes a round: a pairing replay would make can then be
    /// missed, but none is made that replay wouldn't.
    pub(crate) fn set_agent_instructions(&mut self, nonempty: bool) {
        self.ignore_system = nonempty;
    }

    /// Find the result in the loaded window and page its body, as the
    /// provider's response value.
    pub(super) fn respond(
        &self,
        window: LoadedWindow,
        budget: &HistoryBudget,
        structured: bool,
    ) -> Result<Value, String> {
        let LoadedWindow::Sequential {
            entries,
            capped,
            scanned_through,
        } = window
        else {
            return Err("the body view reads a scanned window, not a continuation".into());
        };
        let lookup = Lookup::find(
            &entries,
            self.open_round.as_ref(),
            &self.call_id,
            self.ignore_system,
        );
        match (lookup.found, capped, scanned_through) {
            (Some((index, result)), _, _) => {
                // A result paired by position needs its call in the window:
                // its entry, or the window's start when `open_round` stood
                // in for it. Only then do continuations carry `open_round`
                // on; a result found by its id needs no round.
                let first = entries.first().map_or(index, |(index, _)| *index);
                let from = lookup.paired_from.map_or(index, |from| from.max(first));
                let round = lookup
                    .paired_from
                    .filter(|&paired| paired < first)
                    .and_then(|_| self.carried_round(from));
                page::Found::new(self, (from, index), result, budget, structured)
                    .with_round(round)
                    .respond()
            }
            (None, true, Some(through)) => {
                // An open round's id-less results could still come after
                // the cap; the continuation carries the round's calls so the
                // next scan can pair them without loading the calls again.
                let round = lookup.open_round.map(|(at, entry)| open_round(at, entry));
                self.scanning(through, round, lookup.call_seen_at, budget, structured)
            }
            (None, _, _) => Err(self.missing(lookup.call_seen_at, &entries, scanned_through)),
        }
    }

    /// A capped window ended before the result: say how far the scan got
    /// (`through`), and continue after it with the round still open there.
    fn scanning(
        &self,
        through: u64,
        open_round: Option<Value>,
        call_seen_at: Option<u64>,
        budget: &HistoryBudget,
        structured: bool,
    ) -> Result<Value, String> {
        let mut rest: Map<String, Value> = self
            .arguments
            .iter()
            .filter(|(key, _)| !matches!(key.as_str(), "call_id" | "view" | "index_min"))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        if let Some(round) = open_round {
            rest.insert("open_round".into(), round);
        }
        let next = self.continuation(through + 1, None, Value::Object(rest));
        let seen = call_seen_at
            .map(|index| format!("; the call was seen at entry {index}"))
            .unwrap_or_default();
        let text = format!(
            "[no result for call_id {:?} found through entry {through}: the scan stopped at its \
             limit{seen}{}]\n[continue scanning with {next}]",
            self.call_id,
            budget_note(budget),
        );
        let mut status = json!({
            "status": "scanning",
            "call_id": self.call_id,
            "scanned_through": through,
            "call_seen_at": call_seen_at,
            "next": next,
        });
        if let Some(report) = budget.report() {
            status["budget"] = report;
        }
        let response = response(text, structured.then_some(status));
        if budget.fits_output(&response) {
            Ok(response)
        } else {
            Err(too_small(budget))
        }
    }

    fn missing(
        &self,
        call_seen_at: Option<u64>,
        entries: &[(u64, SessionLogEntry)],
        scanned_through: Option<u64>,
    ) -> String {
        let first = entries.first().map(|(index, _)| *index);
        let range = match (first, scanned_through) {
            (Some(first), Some(last)) => format!("entries {first}-{last}"),
            _ => "the session log (no entries in range)".to_string(),
        };
        match call_seen_at {
            Some(index) => format!(
                "call {:?} (entry {index}) has no recorded result in {range}",
                self.call_id
            ),
            None => format!("no tool result with call_id {:?} in {range}", self.call_id),
        }
    }

    /// The `open_round` a found page's continuation repeats: the one this
    /// read was given, while the continuation's window starts after its
    /// calls entry.
    fn carried_round(&self, index_min: u64) -> Option<Value> {
        self.open_round
            .as_ref()
            .filter(|(at, _)| *at < index_min)
            .map(|(at, entry)| open_round(*at, entry))
    }

    /// A continuation's fixed fields: the result, where to look for it and
    /// the caller's budget. The selector fields are added per page.
    pub(super) fn continuation(
        &self,
        index_min: u64,
        index_max: Option<u64>,
        fields: Value,
    ) -> Value {
        let mut next = Map::new();
        next.insert("call_id".into(), json!(self.call_id));
        next.insert("view".into(), json!("body"));
        next.insert("index_min".into(), json!(index_min));
        if let Some(index_max) = index_max {
            next.insert("index_max".into(), json!(index_max));
        }
        if let Some(max) = self.supplied_max {
            next.insert("max_output_bytes".into(), json!(max));
        }
        if let Value::Object(fields) = fields {
            next.extend(fields.into_iter().filter(|(_, value)| !value.is_null()));
        }
        Value::Object(next)
    }
}

/// Where the call and its result are in a scanned window.
struct Lookup<'a> {
    found: Option<(u64, &'a ToolOutput)>,
    call_seen_at: Option<u64>,
    /// The call's entry, when the result was paired with it by position.
    paired_from: Option<u64>,
    /// The calls entry of a round that holds the call and was still open
    /// when the window ended: a later id-less result could still be its
    /// result.
    open_round: Option<(u64, &'a SessionLogEntry)>,
}

impl<'a> Lookup<'a> {
    /// The first `tool_results` entry holding a result for `call_id` wins:
    /// a round re-logged after compaction repeats the same output. A legacy
    /// round wrote results without ids; replay pairs those with the calls
    /// by position, within the round replay's [`Ordering`] closes, and this
    /// runs the same ordering so it pairs the same result or none. A later
    /// tool call, a non-user message, `Compress` or `Clear` closes a round
    /// before its results arrive, and an id-less result after that belongs
    /// to no call. `open_round`, from an earlier scan, is that round's calls
    /// entry from before the window, and goes first.
    // qual:allow(iosp) reason: "One pass must interleave the id match with replay's ordering transitions, stopping at whichever pairs the call first."
    fn find(
        entries: &'a [(u64, SessionLogEntry)],
        open_round: Option<&'a (u64, SessionLogEntry)>,
        call_id: &str,
        ignore_system: bool,
    ) -> Self {
        let mut lookup = Self {
            found: None,
            call_seen_at: None,
            paired_from: None,
            open_round: None,
        };
        let mut ordering = Ordering::new(ignore_system);
        for (index, entry) in open_round.into_iter().chain(entries) {
            if lookup.by_id(*index, entry, call_id) {
                return lookup;
            }
            // A row replay rejects can't be paired; skip it as replay would
            // never get this far.
            let Ok(kind) = classify(entry, "", true) else {
                continue;
            };
            for action in ordering.accept_row((*index, entry), kind) {
                if lookup.pair(action, call_id) {
                    return lookup;
                }
            }
        }
        lookup
    }

    /// Note the call's own entry, or its result logged under its id.
    /// Returns whether that result was found.
    fn by_id(&mut self, index: u64, entry: &'a SessionLogEntry, call_id: &str) -> bool {
        match entry {
            SessionLogEntry::ToolResults { results, .. } => {
                self.found = results
                    .iter()
                    .find(|r| r.id.as_deref() == Some(call_id))
                    .map(|result| (index, result));
                self.found.is_some()
            }
            SessionLogEntry::ToolCalls { calls, .. }
                if calls.iter().any(|call| call.id.as_deref() == Some(call_id)) =>
            {
                self.call_seen_at.get_or_insert(index);
                self.open_round = Some((index, entry));
                false
            }
            _ => false,
        }
    }

    /// Note a round replay closed. Returns whether it paired an id-less
    /// result with the call.
    fn pair(&mut self, action: Action<(u64, &'a SessionLogEntry)>, call_id: &str) -> bool {
        // A clear drops the open round without closing it as a round: no
        // later result can be its result.
        if matches!(action, Action::Clear) {
            self.open_round = None;
            return false;
        }
        let Action::Round {
            calls: (from, SessionLogEntry::ToolCalls { calls, .. }),
            results,
            ..
        } = action
        else {
            return false;
        };
        if self.open_round.is_some_and(|(at, _)| at == from) {
            self.open_round = None;
        }
        let Some((at, SessionLogEntry::ToolResults { results, .. })) = results else {
            return false;
        };
        let Some(result) = positional_result(calls, results, call_id) else {
            return false;
        };
        self.found = Some((at, result));
        self.paired_from = Some(from);
        true
    }
}

/// The id-less result replay pairs with `call_id`: calls take a result
/// with their own id first, and the rest take id-less results in order.
fn positional_result<'a>(
    calls: &[ToolCall],
    results: &'a [ToolOutput],
    call_id: &str,
) -> Option<&'a ToolOutput> {
    let mut idless = results.iter().filter(|r| r.id.is_none());
    for call in calls {
        let own = call
            .id
            .as_deref()
            .is_some_and(|id| results.iter().any(|r| r.id.as_deref() == Some(id)));
        if own {
            continue;
        }
        let result = idless.next();
        if call.id.as_deref() == Some(call_id) {
            return result;
        }
    }
    None
}

/// The provider response: `text` for the model, and `structured` as
/// `structuredContent` when a script called the tool.
pub(super) fn response(text: String, structured: Option<Value>) -> Value {
    let mut response = json!({"content": [{"type": "text", "text": text}]});
    if let Some(structured) = structured {
        response["structuredContent"] = structured;
    }
    response
}

/// The header's note when the headroom clamp lowered the budget.
pub(super) fn budget_note(budget: &HistoryBudget) -> String {
    if budget.clamped() {
        format!(
            "; held to {} of {} bytes to leave room before compaction",
            budget.applied, budget.requested
        )
    } else {
        String::new()
    }
}

/// The error for a budget that can't hold the header, the note and the
/// smallest unit of body (one row cut to a character, or one character).
pub(super) fn too_small(budget: &HistoryBudget) -> String {
    if budget.clamped() {
        format!(
            "the body header, continuation note and one character of the body do not fit the {} \
             bytes this read is limited to: the session is close to its compaction threshold, \
             so reads are held to a share of the room left (requested {} bytes). Narrow the read \
             instead of raising max_output_bytes: grep for what you need, or page with a smaller \
             limit or byte_limit",
            budget.applied, budget.requested
        )
    } else {
        format!(
            "the body header, continuation note and one character of the body do not fit \
             max_output_bytes {}; retry with a larger max_output_bytes",
            budget.applied
        )
    }
}

#[cfg(test)]
mod tests;
