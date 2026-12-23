//! Grep pages: matching lines with context, grouped into blocks, cut to the
//! budget so that every page shows at least one match and no match is ever
//! skipped or shown twice across pages.

use super::args::GrepQuery;
use super::page::{
    end_of_empty_body, fit_largest_with, fitting_prefix, requested_last, Found, Shown,
};
use super::text::BodyText;
use super::too_small;
use harnx_core::safety::GREP_MAX_LINE_LENGTH;
use rows::{clip, marker_free_widths, render_rows, search, GrepRow, LineKind};
use serde_json::{json, Value};

mod rows;

/// Bytes a row adds besides its text (`n: `, newline), a lower bound used to
/// cap how many rows are tried.
const ROW_OVERHEAD: usize = 4;

/// What the request searches and how its rows are grouped.
struct Search<'t> {
    text: &'t BodyText<'t>,
    query: &'t GrepQuery,
    /// Last line searched.
    last: usize,
    rows: Vec<GrepRow>,
    matches: usize,
}

/// Which rows a page shows and how wide each may be.
#[derive(Debug, Clone, Copy)]
struct Cut {
    start: usize,
    count: usize,
    width: usize,
    context_truncated: bool,
}

impl Found<'_> {
    pub(super) fn grep(&self, text: &BodyText, query: &GrepQuery) -> Result<Value, String> {
        let Some(last) = requested_last(text, query.offset, query.limit)? else {
            let fields = json!({
                "mode": "grep",
                "matches": 0,
                "breaks_before": [],
                "context_truncated": false,
            });
            return self.checked(self.assemble(text, end_of_empty_body(fields)));
        };
        let (rows, matches) = search(
            text,
            &query.regex,
            query.context,
            query.offset..=last,
            std::time::Instant::now() + rows::SEARCH_TIME_LIMIT,
        )?;
        let search = Search {
            text,
            query,
            last,
            rows,
            matches,
        };
        if search.matches == 0 {
            let cut = Cut {
                start: 0,
                count: 0,
                width: GREP_MAX_LINE_LENGTH,
                context_truncated: false,
            };
            return self.fitted(&search, cut);
        }
        let cut = self.cut(&search).ok_or_else(|| too_small(self.budget))?;
        self.fitted(&search, cut)
    }

    fn fitted(&self, search: &Search, cut: Cut) -> Result<Value, String> {
        self.checked(self.assemble(search.text, self.grep_page(search, cut)))
    }

    /// The rows that fit, with at least one match among them.
    fn cut(&self, search: &Search) -> Option<Cut> {
        let first_match = search
            .rows
            .iter()
            .position(|row| row.kind == LineKind::Match)?;
        // Leading context goes before the match does.
        let mut starts = vec![0, first_match];
        starts.dedup();
        for start in starts {
            if let Some(cut) = self
                .largest(search, start)
                .filter(|cut| cut.has_match(search))
            {
                return Some(cut);
            }
        }
        // One match row alone is too wide: narrow its window.
        let narrow = |width| Cut {
            start: first_match,
            count: 1,
            width,
            context_truncated: first_match > 0
                || trailing(search, first_match, search.rows.len()) > 0,
        };
        let row = search.rows[first_match];
        let steps = marker_free_widths(search.text.line(row.n), row);
        fit_largest_with(GREP_MAX_LINE_LENGTH, &steps, self.budget, |width| {
            self.assemble(search.text, self.grep_page(search, narrow(width)))
        })
        .map(|(width, _)| narrow(width))
    }

    /// The most rows from `start` that fit once cut as [`adjust`] cuts them.
    fn largest(&self, search: &Search, start: usize) -> Option<Cut> {
        let sizes = search.rows[start..].iter().map(|row| {
            clip(search.text.line(row.n), *row, GREP_MAX_LINE_LENGTH).len() + ROW_OVERHEAD
        });
        let cap = fitting_prefix(sizes, self.budget.applied);
        // A page stops needing a continuation once its last match is in,
        // either by count or when it takes every row left. Within a page, it
        // also shrinks where a match's trailing context completes and its
        // "context truncated" note goes away.
        let matches: Vec<usize> = (start..search.rows.len())
            .filter(|&index| search.rows[index].kind == LineKind::Match)
            .take_while(|&index| index - start < cap)
            .collect();
        let last_match = search
            .rows
            .iter()
            .rposition(|row| row.kind == LineKind::Match)
            .filter(|&last| last >= start)
            .map(|last| last + 1 - start);
        let completions = matches
            .iter()
            .map(|&index| index + 1 + trailing(search, index, search.rows.len()) - start);
        let steps: Vec<usize> = last_match
            .into_iter()
            .chain(completions)
            .chain([search.rows.len() - start, cap])
            .collect();
        fit_largest_with(cap, &steps, self.budget, |count| {
            self.assemble(
                search.text,
                self.grep_page(search, adjust(search, start, count)),
            )
        })
        .map(|(count, _)| adjust(search, start, count))
    }

    fn grep_page(&self, search: &Search, cut: Cut) -> Shown {
        let shown = &search.rows[cut.start..cut.start + cut.count];
        let last_match = shown.iter().rev().find(|row| row.kind == LineKind::Match);
        let remaining = last_match.is_some_and(|last| {
            search.rows[cut.start + cut.count..]
                .iter()
                .any(|row| row.kind == LineKind::Match && row.n > last.n)
        });
        let next = last_match.filter(|_| remaining).map(|last| {
            let offset = last.n + 1;
            self.next(json!({
                "grep": search.query.pattern,
                "context": search.query.context,
                "offset": offset,
                "limit": search.query.limit.map(|limit| search.query.offset + limit - offset),
            }))
        });
        let (text, rows, breaks) = render_rows(search, shown, cut.width, self.structured);
        Shown {
            detail: grep_detail(search, shown),
            text,
            note: grep_note(search, next.as_ref(), cut.context_truncated),
            fields: json!({
                "mode": "grep",
                "matches": search.matches,
                "rows": rows,
                "breaks_before": breaks,
                "context_truncated": cut.context_truncated,
            }),
            truncated: next.is_some() || cut.context_truncated,
            next,
        }
    }
}

impl Cut {
    fn has_match(&self, search: &Search) -> bool {
        search.rows[self.start..self.start + self.count]
            .iter()
            .any(|row| row.kind == LineKind::Match)
    }
}

/// Cut `count` rows from `start` at the last whole block when one with a
/// match fits and matches remain after the rows; otherwise keep the rows up
/// to the end of the last shown match's context, noting when that context was
/// cut short. Without a match among the rows, they are left as they are.
fn adjust(search: &Search, start: usize, count: usize) -> Cut {
    let rows = &search.rows;
    let end = start + count;
    // Rows before `start` are the first match's leading context, left out.
    let cut = |count, context_truncated| Cut {
        start,
        count,
        width: GREP_MAX_LINE_LENGTH,
        context_truncated: context_truncated || start > 0,
    };
    if end == rows.len() {
        return cut(count, false);
    }
    // Once every match is in, trimming trailing context is better than
    // cutting back to an earlier block: the page needs no continuation.
    let matches_left = rows[end..].iter().any(|row| row.kind == LineKind::Match);
    let boundary = (start + 1..=end)
        .rev()
        .filter(|_| matches_left)
        .find(|&stop| {
            rows[stop].block != rows[stop - 1].block
                && rows[start..stop]
                    .iter()
                    .any(|row| row.kind == LineKind::Match)
        });
    if let Some(stop) = boundary {
        return cut(stop - start, false);
    }
    let Some(last) = rows[start..end]
        .iter()
        .rposition(|row| row.kind == LineKind::Match)
        .map(|position| start + position)
    else {
        return cut(count, false);
    };
    let shown = trailing(search, last, end);
    let wanted = trailing(search, last, rows.len());
    cut(last + 1 + shown - start, shown < wanted)
}

/// Rows of the match at `index`'s trailing context before row `end`.
fn trailing(search: &Search, index: usize, end: usize) -> usize {
    let rows = &search.rows;
    let reach = rows[index].n + search.query.context;
    rows[index + 1..end]
        .iter()
        .take_while(|row| row.block == rows[index].block && row.n <= reach)
        .count()
}

fn grep_detail(search: &Search, shown: &[GrepRow]) -> String {
    let showing = match (shown.first(), shown.last()) {
        (Some(first), Some(last)) => format!(", showing lines {}-{}", first.n, last.n),
        _ => String::new(),
    };
    format!(
        "grep {:?} context {} in lines {}-{}: {} matching lines{showing}",
        search.query.pattern,
        search.query.context,
        search.query.offset,
        search.last,
        search.matches
    )
}

fn grep_note(search: &Search, next: Option<&Value>, context_truncated: bool) -> String {
    let context = if context_truncated {
        "; context truncated"
    } else {
        ""
    };
    match next {
        Some(next) => format!("[cut at max_output_bytes{context}: continue with {next}]"),
        None if search.matches == 0 => {
            format!(
                "[no matches in lines {}-{}]",
                search.query.offset, search.last
            )
        }
        None => format!(
            "[no more matches in lines {}-{}{context}]",
            search.query.offset, search.last
        ),
    }
}
