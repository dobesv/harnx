//! Grep rows: finding the matches, merging their context into blocks, and
//! rendering rows clipped to a readable width.

use super::Search;
use crate::session_history::body::text::BodyText;
use fancy_regex::Regex;
use serde_json::{json, Value};
use std::ops::RangeInclusive;
use std::time::{Duration, Instant};

/// Wall-clock limit on one body search.
pub(super) const SEARCH_TIME_LIMIT: Duration = Duration::from_secs(10);

/// A match row's window starts this fraction (1/N) of its width before the
/// match, so some text leading up to it shows.
const MATCH_LEAD_DIVISOR: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LineKind {
    Match,
    Context,
}

/// One line of grep output.
#[derive(Debug, Clone, Copy)]
pub(super) struct GrepRow {
    pub(super) n: usize,
    pub(super) kind: LineKind,
    /// Which merged block the row belongs to.
    pub(super) block: usize,
    /// First match in the line, in characters, for a match row's window.
    pub(super) match_start: usize,
}

/// Every match in `lines` and its context rows, in merged
/// blocks, with the number of matches.
pub(super) fn search(
    text: &BodyText,
    regex: &Regex,
    context: usize,
    lines: RangeInclusive<usize>,
    deadline: Instant,
) -> Result<(Vec<GrepRow>, usize), String> {
    search_by(text, regex, context, lines, &expiry(deadline, Instant::now))
}

/// The error for a search that passed its deadline at body line `n`, if
/// `now()` is past `deadline`.
fn expiry(deadline: Instant, now: impl Fn() -> Instant) -> impl Fn(usize) -> Option<String> {
    move |n| {
        (now() >= deadline).then(|| {
            format!(
                "grep stopped at body line {n}: the search took longer than {}s; \
                 narrow it with offset/limit or a simpler pattern",
                SEARCH_TIME_LIMIT.as_secs()
            )
        })
    }
}

/// [`search`] with the deadline check `expired`, so a test can move time.
///
/// The search runs synchronously after the load's timeout, so it carries its
/// own: each line is bounded by the backtrack limit, and the whole search by
/// the deadline, checked after every regex call (so a slow last line can't
/// return a page late) and while building rows.
fn search_by(
    text: &BodyText,
    regex: &Regex,
    context: usize,
    lines: RangeInclusive<usize>,
    expired: &dyn Fn(usize) -> Option<String>,
) -> Result<(Vec<GrepRow>, usize), String> {
    let found = find(text, regex, lines, expired)?;
    let rows = context_rows(&found, context, text.total_lines(), expired)?;
    Ok((rows, found.len()))
}

/// Each matching line in `lines` with its first match's character column.
fn find(
    text: &BodyText,
    regex: &Regex,
    lines: RangeInclusive<usize>,
    expired: &dyn Fn(usize) -> Option<String>,
) -> Result<Vec<(usize, usize)>, String> {
    let mut found = Vec::new();
    for n in lines {
        let line = text.line(n);
        let hit = regex
            .find(line)
            .map_err(|error| format!("grep failed on body line {n}: {error}"))?;
        if let Some(hit) = hit {
            found.push((n, line[..hit.start()].chars().count()));
        }
        if let Some(error) = expired(n) {
            return Err(error);
        }
    }
    Ok(found)
}

/// The matches and their `context` lines as rows, overlapping or adjacent
/// ranges merged into one block.
fn context_rows(
    found: &[(usize, usize)],
    context: usize,
    total: usize,
    expired: &dyn Fn(usize) -> Option<String>,
) -> Result<Vec<GrepRow>, String> {
    let mut blocks: Vec<(usize, usize)> = Vec::new();
    for &(n, _) in found {
        let (low, high) = (n.saturating_sub(context).max(1), (n + context).min(total));
        match blocks.last_mut() {
            Some(block) if low <= block.1 + 1 => block.1 = block.1.max(high),
            _ => blocks.push((low, high)),
        }
    }
    let mut rows = Vec::new();
    for (block, &(low, high)) in blocks.iter().enumerate() {
        for n in low..=high {
            // A wide context can make one block most of the body.
            if let Some(error) = expired(n) {
                return Err(error);
            }
            let hit = found
                .binary_search_by_key(&n, |&(line, _)| line)
                .ok()
                .map(|index| found[index].1);
            rows.push(GrepRow {
                n,
                kind: if hit.is_some() {
                    LineKind::Match
                } else {
                    LineKind::Context
                },
                block,
                match_start: hit.unwrap_or(0),
            });
        }
    }
    Ok(rows)
}

/// The rows as text (`n: ` match, `n- ` context, `--` between blocks), as
/// structured rows when a script asked, and the lines that start a new
/// block.
pub(super) fn render_rows(
    search: &Search,
    shown: &[GrepRow],
    width: usize,
    structured: bool,
) -> (String, Vec<Value>, Vec<usize>) {
    let mut lines = Vec::with_capacity(shown.len());
    let mut rows = Vec::new();
    let mut breaks = Vec::new();
    for (index, row) in shown.iter().enumerate() {
        if index > 0 && row.block != shown[index - 1].block {
            lines.push("--".to_string());
            breaks.push(row.n);
        }
        let text = clip(search.text.line(row.n), *row, width);
        let (mark, kind) = match row.kind {
            LineKind::Match => (':', "match"),
            LineKind::Context => ('-', "context"),
        };
        lines.push(format!("{}{mark} {text}", row.n));
        if structured {
            rows.push(json!({"n": row.n, "kind": kind, "text": text}));
        }
    }
    (lines.join("\n"), rows, breaks)
}

/// A row cut to `width` characters: a match row to a window around its
/// first match, a context row from its start, each with the counts of
/// characters left out.
pub(super) fn clip(line: &str, row: GrepRow, width: usize) -> String {
    let length = line.chars().count();
    if length <= width {
        return line.to_string();
    }
    let (start, end) = match row.kind {
        LineKind::Match => {
            let start = row.match_start.saturating_sub(width / MATCH_LEAD_DIVISOR);
            let end = (start + width).min(length);
            (end - width, end)
        }
        LineKind::Context => (0, width),
    };
    let byte = |chars: usize| {
        line.char_indices()
            .nth(chars)
            .map_or(line.len(), |(i, _)| i)
    };
    let mut clipped = String::new();
    if start > 0 {
        clipped.push_str(&format!("[...{start} chars] "));
    }
    clipped.push_str(&line[byte(start)..byte(end)]);
    if end < length {
        clipped.push_str(&format!(" [...{} chars]", length - end));
    }
    clipped
}

/// The widths at which a match row's window, as [`clip`] cuts it, reaches
/// the line's start, its end, and both. The row loses an elision marker
/// there, so it can be smaller than a slightly narrower one; between these
/// widths it only grows.
pub(super) fn marker_free_widths(line: &str, row: GrepRow) -> [usize; 3] {
    let length = line.chars().count();
    let to_start = row.match_start * MATCH_LEAD_DIVISOR;
    // The smallest width whose part from the match on (all but the lead)
    // covers the rest of the line.
    let rest = length - row.match_start;
    let to_end = rest.saturating_sub(1) * MATCH_LEAD_DIVISOR / (MATCH_LEAD_DIVISOR - 1) + 1;
    [to_start, to_end, length]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_search_past_its_deadline_stops_with_advice() {
        let text = BodyText::new("a\nb\nc");
        let regex = Regex::new("b").unwrap();
        let error = search(&text, &regex, 0, 1..=3, Instant::now()).unwrap_err();
        assert!(
            error.starts_with("grep stopped at body line 1: the search took longer than 10s"),
            "{error}"
        );
        let (rows, matches) =
            search(&text, &regex, 0, 1..=3, Instant::now() + SEARCH_TIME_LIMIT).unwrap();
        assert_eq!((rows.len(), matches), (1, 1));
    }

    /// Search `body` for "b" with a clock that is on time for its first
    /// `on_time` reads, then at the deadline.
    fn search_timed(
        body: &str,
        context: usize,
        on_time: usize,
    ) -> Result<(Vec<GrepRow>, usize), String> {
        let text = BodyText::new(body);
        let deadline = Instant::now();
        let reads = std::cell::Cell::new(0);
        let now = move || {
            reads.set(reads.get() + 1);
            if reads.get() <= on_time {
                deadline - Duration::from_secs(1)
            } else {
                deadline
            }
        };
        let lines = 1..=text.total_lines();
        search_by(
            &text,
            &Regex::new("b").unwrap(),
            context,
            lines,
            &expiry(deadline, now),
        )
    }

    /// The deadline passes after the clock's first read. Checked only
    /// before each regex call, a one-line search read the clock once, before
    /// its regex ran, and returned its page late; any later read refuses it.
    #[test]
    fn a_search_that_ends_past_its_deadline_fails() {
        let error = search_timed("b", 0, 1).unwrap_err();
        assert!(error.starts_with("grep stopped at body line 1:"), "{error}");
        let (rows, matches) = search_timed("b", 0, usize::MAX).unwrap();
        assert_eq!((rows.len(), matches), (1, 1));
    }

    /// Building the rows checks the deadline on every row: here three regex
    /// calls and the first row are on time, and the second row is late.
    #[test]
    fn building_context_rows_past_the_deadline_fails() {
        let error = search_timed("a\nb\nc", 1, 4).unwrap_err();
        assert!(error.starts_with("grep stopped at body line 2:"), "{error}");
        let (rows, matches) = search_timed("a\nb\nc", 1, 6).unwrap();
        assert_eq!((rows.len(), matches), (3, 1));
    }

    /// Between the reported widths a wider row is never smaller, for matches
    /// at every position of lines short and long enough to need markers with
    /// one, two and three digits.
    #[test]
    fn a_match_row_shrinks_only_at_its_marker_free_widths() {
        for length in [1, 2, 7, 40, 130] {
            let line = "x".repeat(length);
            for match_start in 0..=length {
                let row = GrepRow {
                    n: 1,
                    kind: LineKind::Match,
                    block: 0,
                    match_start,
                };
                let steps = marker_free_widths(&line, row);
                for width in 2..=length + 1 {
                    let (narrower, wider) = (clip(&line, row, width - 1), clip(&line, row, width));
                    assert!(
                        wider.len() >= narrower.len() || steps.contains(&width),
                        "{length} characters, match at {match_start}: width {width} shrinks \
                         {narrower:?} to {wider:?}, not among {steps:?}"
                    );
                }
            }
        }
    }
}
