//! One page of a found result's body: line and byte paging, and the
//! response every mode shares. Grep pages are built in the sibling `grep`
//! module from the same pieces.

use super::text::BodyText;
use super::{budget_note, response, BodyRead, Selector};
use crate::session_history::budget::HistoryBudget;
use harnx_core::session::ToolOutput;
use serde_json::{json, Value};

/// A result found for the request, ready to page.
pub(super) struct Found<'a> {
    pub(super) request: &'a BodyRead,
    pub(super) entry_index: u64,
    /// Where a continuation's window starts: the result's entry, or its
    /// call's for a legacy result paired with the call by position.
    window_start: u64,
    /// The `open_round` continuations repeat: set only for a result paired
    /// by position with a calls entry from before the window.
    round: Option<Value>,
    tool: &'a str,
    body: String,
    pub(super) budget: &'a HistoryBudget,
    pub(super) structured: bool,
}

/// What one page shows, before the shared header and fields are added.
pub(super) struct Shown {
    /// The mode's part of the header, e.g. `lines 3-4`.
    pub(super) detail: String,
    /// The page's text between the header and the note.
    pub(super) text: String,
    /// The last line: where to continue, or that the body ended.
    pub(super) note: String,
    /// Mode-specific structured fields (`mode`, `rows`, ...).
    pub(super) fields: Value,
    pub(super) truncated: bool,
    pub(super) next: Option<Value>,
}

impl<'a> Found<'a> {
    pub(super) fn new(
        request: &'a BodyRead,
        (window_start, entry_index): (u64, u64),
        result: &'a ToolOutput,
        budget: &'a HistoryBudget,
        structured: bool,
    ) -> Self {
        Self {
            request,
            entry_index,
            window_start,
            round: None,
            tool: &result.name,
            body: super::tool_result_body(result),
            budget,
            structured,
        }
    }

    /// Carry `round` as the continuation's `open_round`.
    pub(super) fn with_round(mut self, round: Option<Value>) -> Self {
        self.round = round;
        self
    }

    pub(super) fn respond(&self) -> Result<Value, String> {
        let text = BodyText::new(&self.body);
        match &self.request.selector {
            Selector::Lines { offset, limit } => self.lines(&text, *offset, *limit),
            Selector::Grep(query) => self.grep(&text, query),
            Selector::Bytes {
                byte_offset,
                byte_limit,
            } => self.bytes(&text, *byte_offset, *byte_limit),
        }
    }

    /// The response for one page: header, text and note for the model, and
    /// the same page as fields for a script.
    pub(super) fn assemble(&self, text: &BodyText, shown: Shown) -> Value {
        let header = format!(
            "[call_id {:?} ({}), entry {}: {} lines, {} bytes; {}{}]",
            self.request.call_id,
            self.tool,
            self.entry_index,
            text.total_lines(),
            text.body.len(),
            shown.detail,
            budget_note(self.budget),
        );
        let plain = if shown.text.is_empty() {
            format!("{header}\n{}", shown.note)
        } else {
            format!("{header}\n{}\n{}", shown.text, shown.note)
        };
        let structured = self.structured.then(|| {
            let mut fields = json!({
                "status": "found",
                "call_id": self.request.call_id,
                "tool": self.tool,
                "entry_index": self.entry_index,
                "total_lines": text.total_lines(),
                "total_bytes": text.body.len(),
            });
            if let (Some(fields), Value::Object(extra)) = (fields.as_object_mut(), shown.fields) {
                fields.extend(extra);
            }
            fields["truncated"] = json!(shown.truncated);
            fields["next"] = shown.next.clone().unwrap_or(Value::Null);
            if let Some(report) = self.budget.report() {
                fields["budget"] = report;
            }
            fields
        });
        response(plain, structured)
    }

    /// `page` if it fits the budget; pages built without a fitting search
    /// (an empty body, the end of the body) are checked here.
    pub(super) fn checked(&self, page: Value) -> Result<Value, String> {
        if self.budget.fits_output(&page) {
            Ok(page)
        } else {
            Err(super::too_small(self.budget))
        }
    }

    /// The continuation for this result with the page's selector fields.
    /// Pinned to the result's own entry with `index_max`, so following it
    /// loads that one entry (or its round) instead of scanning on from it.
    pub(super) fn next(&self, mut fields: Value) -> Value {
        if let (Some(round), Value::Object(fields)) = (&self.round, &mut fields) {
            fields.insert("open_round".into(), round.clone());
        }
        self.request
            .continuation(self.window_start, Some(self.entry_index), fields)
    }

    /// Whole lines from `offset`, as many of the requested ones as fit.
    fn lines(&self, text: &BodyText, offset: usize, limit: Option<usize>) -> Result<Value, String> {
        let Some(last) = requested_last(text, offset, limit)? else {
            return self.checked(self.assemble(text, end_of_empty_body(json!({"mode": "lines"}))));
        };
        // Each line takes at least its own bytes, so later ones can't fit.
        let cap = fitting_prefix(
            (offset..=last).map(|n| text.line(n).len() + 1),
            self.budget.applied,
        );
        let page = fit_largest(cap, self.budget, |count| {
            self.assemble(text, self.line_page(text, offset, limit, last, count))
        });
        match page {
            Some((_, page)) => Ok(page),
            None => self.long_line(text, offset),
        }
    }

    fn line_page(
        &self,
        text: &BodyText,
        offset: usize,
        limit: Option<usize>,
        last: usize,
        count: usize,
    ) -> Shown {
        let shown_last = offset + count - 1;
        let complete = shown_last == last;
        let next = if complete {
            (last < text.total_lines())
                .then(|| self.next(json!({"offset": last + 1, "limit": limit})))
        } else {
            Some(self.next(json!({
                "offset": shown_last + 1,
                "limit": limit.map(|limit| limit - count),
            })))
        };
        let note = match (&next, complete) {
            (None, _) => "[end of body]".to_string(),
            (Some(next), true) => format!("[more lines: continue with {next}]"),
            (Some(next), false) => {
                format!("[cut at max_output_bytes after line {shown_last}: continue with {next}]")
            }
        };
        let lines = offset..=shown_last;
        let rows: Vec<Value> = if self.structured {
            lines
                .clone()
                .map(|n| json!({"n": n, "kind": "line", "text": text.line(n)}))
                .collect()
        } else {
            Vec::new()
        };
        Shown {
            detail: format!("lines {offset}-{shown_last}"),
            text: lines
                .map(|n| format!("{n}: {}", text.line(n)))
                .collect::<Vec<_>>()
                .join("\n"),
            note,
            fields: json!({"mode": "lines", "rows": rows}),
            truncated: !complete,
            next,
        }
    }
}

/// An empty body's page; `fields` are the mode's own (`mode` and any
/// counts), to which the empty `rows` are added.
pub(super) fn end_of_empty_body(mut fields: Value) -> Shown {
    fields["rows"] = json!([]);
    Shown {
        detail: "empty body".to_string(),
        text: String::new(),
        note: "[end of body]".to_string(),
        fields,
        truncated: false,
        next: None,
    }
}

/// The last line of `limit` lines from `offset`, cut to the body, or
/// `None` for an empty body read from its start.
pub(super) fn requested_last(
    text: &BodyText,
    offset: usize,
    limit: Option<usize>,
) -> Result<Option<usize>, String> {
    let total = text.total_lines();
    if total == 0 && offset == 1 {
        return Ok(None);
    }
    if offset > total {
        return Err(format!(
            "offset {offset} is past the end of the body ({total} lines)"
        ));
    }
    Ok(Some(
        limit.map_or(total, |limit| (offset + limit - 1).min(total)),
    ))
}

/// How many of `sizes`, taken in order, can fit in `budget` bytes in total.
pub(super) fn fitting_prefix(sizes: impl Iterator<Item = usize>, budget: usize) -> usize {
    let mut used = 0usize;
    sizes
        .take_while(|size| {
            used = used.saturating_add(*size);
            used <= budget
        })
        .count()
}

/// The largest `count` in `1..=max` whose response fits `budget`, with that
/// response. Sizes grow with `count` except at the page that completes the
/// read: it drops the continuation from its note, so it can fit where the
/// page one short of it doesn't. That page is `max` for line and byte pages;
/// see [`fit_largest_with`].
pub(super) fn fit_largest(
    max: usize,
    budget: &HistoryBudget,
    build: impl Fn(usize) -> Value,
) -> Option<(usize, Value)> {
    fit_largest_with(max, &[max], budget, build)
}

/// [`fit_largest`] for responses whose size grows with `count` only between
/// `steps`: each step starts a range where the size may first drop (a page
/// that stops needing a continuation, or a grep match whose context is now
/// complete) and then grows again. The ranges are tried from the last, so the
/// largest count that fits wins; the response returned is always one that was
/// measured to fit.
///
/// The last few steps are probed one by one, since the drops there are the
/// large ones (the continuation goes away). Below them, step starts are taken
/// to grow with the step, so the rest are binary searched: a grep page can
/// have a step per match, and probing each would rebuild near-budget pages
/// once per match.
pub(super) fn fit_largest_with(
    max: usize,
    steps: &[usize],
    budget: &HistoryBudget,
    build: impl Fn(usize) -> Value,
) -> Option<(usize, Value)> {
    const PROBED: usize = 4;
    let mut starts: Vec<usize> = steps
        .iter()
        .copied()
        .filter(|step| (2..=max).contains(step))
        .collect();
    starts.push(1);
    starts.sort_unstable();
    starts.dedup();
    let range_end = |index: usize| starts.get(index + 1).map_or(max, |next| next - 1);
    let probed = starts.len().saturating_sub(PROBED);
    for index in (probed..starts.len()).rev() {
        let first = build(starts[index]);
        if budget.fits_output(&first) {
            return Some(largest_from(
                starts[index],
                first,
                range_end(index),
                budget,
                &build,
            ));
        }
    }
    // The last step in `0..probed` whose start fits.
    let (mut low, mut high, mut best) = (0, probed, None);
    while low < high {
        let middle = low + (high - low) / 2;
        let candidate = build(starts[middle]);
        if budget.fits_output(&candidate) {
            best = Some((middle, candidate));
            low = middle + 1;
        } else {
            high = middle;
        }
    }
    best.map(|(index, first)| largest_from(starts[index], first, range_end(index), budget, &build))
}

/// Binary search in `start..=end` given that `start` fits as `first`.
fn largest_from(
    start: usize,
    first: Value,
    end: usize,
    budget: &HistoryBudget,
    build: &impl Fn(usize) -> Value,
) -> (usize, Value) {
    let (mut low, mut high, mut best) = (start + 1, end, (start, first));
    while low <= high {
        let middle = low + (high - low) / 2;
        let candidate = build(middle);
        if budget.fits_output(&candidate) {
            best = (middle, candidate);
            low = middle + 1;
        } else {
            high = middle - 1;
        }
    }
    best
}
