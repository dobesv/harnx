//! Pure, bounded previews of oversized text for callers that retain (or cannot
//! retain) the original themselves. No storage, no I/O.
use super::{text, OverflowOutline};
use crate::size::human_size;
use crate::{resolve_format, Format, FormatHint};
use harnx_core::safety::sanitize_output_text;
use head_tail::{clip, head_tail};
use serde_json::Value;

/// Where the full original can be read back.
#[derive(Clone, Copy, Debug)]
pub struct Recovery<'a> {
    /// Tool that reads the original, e.g. `attachment_read`.
    pub tool: &'a str,
    /// Arguments common to every recovery call, e.g. `{"url": "cid:media:…"}`.
    /// Must be a JSON object; previews add `select`, `view`, `language`,
    /// `byte_offset`/`byte_limit` as needed.
    pub args: &'a Value,
}

/// Build a model-facing preview of `source` whose UTF-8 length is at most `budget`.
///
/// - Source that already fits is returned (control characters removed).
/// - With `recover`, a structural outline is tried first (format from
///   [`resolve_format`] with `hint`, the resolver `attachment_read` uses), with
///   outline IDs and paths plus `select` instructions for `recover.tool`. If no
///   useful outline fits, a head/tail preview names the omitted byte range and
///   how to read it.
/// - Without `recover` (original not retained), JSON gets a summary of the root
///   and its top-level entries (kinds, counts and sizes, no IDs); everything
///   else gets a head/tail preview marked "original not retained".
///
/// This is synchronous and may parse for up to the index time budget (about
/// 2 seconds); call it from blocking context (`spawn_blocking`) in async code.
pub fn preview(
    source: &str,
    hint: &FormatHint<'_>,
    budget: usize,
    recover: Option<&Recovery<'_>>,
) -> String {
    if source.len() <= budget {
        return clip(sanitize_output_text(source), budget);
    }
    let structured = match recover {
        Some(recover) => outline(source, hint, budget, recover),
        None => json_summary(source, hint, budget),
    };
    let preview = structured.unwrap_or_else(|| head_tail(source, budget, recover));
    clip(preview, budget)
}

fn outline(
    source: &str,
    hint: &FormatHint<'_>,
    budget: usize,
    recover: &Recovery<'_>,
) -> Option<String> {
    let outline = OverflowOutline::prepare_blocking(source, hint)?;
    let mut common = recover.args.clone();
    let args = common.as_object_mut()?;
    args.entry("language")
        .or_insert_with(|| outline.index.format.name().into());
    // `fit` measures the JSON-encoded string, which is never shorter than the text.
    outline
        .fit(budget, |page| text(page, recover.tool, &common))
        .filter(|text| text.len() <= budget)
}

const SUMMARY_DEPTH: usize = 2;

fn json_summary(source: &str, hint: &FormatHint<'_>, budget: usize) -> Option<String> {
    if resolve_format(hint, source).ok()?? != Format::Json {
        return None;
    }
    let outline = OverflowOutline::prepare_blocking(source, hint)?;
    let rows: Vec<_> = outline
        .index
        .entries
        .iter()
        .filter(|entry| entry.depth <= SUMMARY_DEPTH)
        .collect();
    let mut summary = format!(
        "[Original not retained: {} of JSON; showing the root and its top-level entries.]\n",
        human_size(source.len())
    );
    let mut shown = 0;
    for (i, entry) in rows.iter().enumerate() {
        let indent = "  ".repeat(entry.depth - 1);
        let row = format!("{indent}{}\n", sanitize_output_text(&entry.signature));
        let more = rows.len() - i - 1;
        let footer = if more > 0 {
            format!("… {more} more top-level entries\n")
        } else {
            String::new()
        };
        if summary.len() + row.len() + footer.len() > budget {
            break;
        }
        summary.push_str(&row);
        shown += 1;
    }
    if shown == 0 {
        return None;
    }
    if shown < rows.len() {
        summary.push_str(&format!(
            "… {} more top-level entries\n",
            rows.len() - shown
        ));
    }
    Some(summary)
}

mod head_tail;

#[cfg(test)]
mod tests;
