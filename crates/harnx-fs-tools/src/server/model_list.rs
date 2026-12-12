//! Whole display-row fitting; filenames are never reparsed to find row cuts.
use super::FsServer;
use harnx_core::safety::DEFAULT_MAX_BYTES;
use harnx_toolset::ToolProgressLocation;
use rmcp::model::{CallToolResult, ContentBlock, ErrorData};
use serde_json::Value;
use std::path::{Path, PathBuf};
mod format;
use format::{compact_content, legacy};
use harnx_toolset::ToolProgressPatch;
use harnx_toolset_server::listing_presentation::{self, ListingContent, ListingPresenter};
use std::hash::{Hash, Hasher};

#[derive(Clone, Copy)]
pub(super) enum ListingFacts {
    Ls {
        scan_count: usize,
        limit_reached: bool,
    },
    Find {
        max_results: usize,
        limit_reached: bool,
        found_any: bool,
    },
    NotDirectory,
}

pub(super) fn model_listing(
    rows: Vec<String>,
    path: &str,
    facts: ListingFacts,
) -> Result<CallToolResult, ErrorData> {
    let result = legacy(&rows, path, facts);
    let presenter = presenter(&result, &rows, facts);
    register_or_present(result, presenter)
}

pub(super) fn not_directory(path: &str) -> Result<CallToolResult, ErrorData> {
    let result = CallToolResult::error(vec![ContentBlock::text(format!(
        "'{path}' is not a directory. Use read_file for files."
    ))]);
    let presenter = presenter(&result, &[], ListingFacts::NotDirectory);
    register_or_present(result, presenter)
}

fn register_or_present(
    mut result: CallToolResult,
    presenter: ListingPresenter,
) -> Result<CallToolResult, ErrorData> {
    if let Some(presenter) = listing_presentation::register(presenter) {
        listing_presentation::present(presenter, &mut result)
            .map_err(|message| ErrorData::internal_error(message, None))?;
    }
    Ok(result)
}

// qual:allow(complexity, error_handling) reason: "Typed MCP content serializes infallibly; an error here is a programming error."
fn fingerprint(content: &[ContentBlock]) -> u64 {
    let mut hasher = std::hash::DefaultHasher::new();
    serde_json::to_vec(content)
        .expect("listing content serializes")
        .hash(&mut hasher);
    hasher.finish()
}

// qual:allow(complexity, error_handling) reason: "Strings serialize infallibly; keep impossible serialization failures visible."
fn presenter(original: &CallToolResult, rows: &[String], facts: ListingFacts) -> ListingPresenter {
    let expected = fingerprint(&original.content);
    let count = rows.len();
    let error = original.is_error;
    // Only retain cuts that could possibly fit. A giant first row cannot be
    // skipped in favour of later small rows.
    let mut cuts = vec![(0usize, 0usize)];
    let (mut end, mut encoded) = (0, 0);
    for (i, row) in rows.iter().enumerate() {
        end += row.len() + usize::from(i > 0);
        encoded +=
            serde_json::to_vec(row).expect("row serializes").len() - 2 + 2 * usize::from(i > 0);
        if encoded > DEFAULT_MAX_BYTES {
            break;
        }
        cuts.push((end, encoded));
    }
    Box::new(move |result| {
        if result.is_error != error || fingerprint(&result.content) != expected {
            return Err(listing_presentation::DELIVERY_FAILURE);
        }
        choose(result, &cuts, count, facts, DEFAULT_MAX_BYTES)
    })
}

fn choose(
    result: &CallToolResult,
    cuts: &[(usize, usize)],
    count: usize,
    facts: ListingFacts,
    cap: usize,
) -> Result<ListingContent, &'static str> {
    if serde_json::to_vec(result)
        .map_err(|_| listing_presentation::DELIVERY_FAILURE)?
        .len()
        <= cap
    {
        return Ok(ListingContent {
            content: result.content.clone(),
            progress: None,
        });
    }
    let mut skeleton = result.clone();
    skeleton.content.clear();
    let base = serde_json::to_vec(&skeleton)
        .map_err(|_| listing_presentation::DELIVERY_FAILURE)?
        .len()
        - 2;
    let text = result
        .content
        .first()
        .and_then(|block| block.as_text())
        .map(|text| text.text.as_str())
        .ok_or(listing_presentation::DELIVERY_FAILURE)?;
    // Notice branches and digit widths need not be monotone. Measure each small
    // skeleton plus exact escaped prefix bytes, then build only the winner.
    for shown in (0..cuts.len()).rev() {
        let empty = compact_content("", shown, count, facts);
        let delimiter_bytes = if shown > 0
            && empty
                .first()
                .and_then(|b| b.as_text())
                .is_some_and(|b| b.text.starts_with('['))
        {
            r"\n\n".len()
        } else {
            0
        };
        let size = base
            + serde_json::to_vec(&empty)
                .map_err(|_| listing_presentation::DELIVERY_FAILURE)?
                .len()
            + cuts[shown].1
            + delimiter_bytes;
        if size <= cap {
            let prefix = text
                .get(..cuts[shown].0)
                .ok_or(listing_presentation::DELIVERY_FAILURE)?;
            let content = compact_content(prefix, shown, count, facts);
            return Ok(ListingContent {
                content,
                progress: None,
            });
        }
    }
    minimum_content(base, cap, count, facts)
}

fn minimum_content(
    base: usize,
    cap: usize,
    count: usize,
    facts: ListingFacts,
) -> Result<ListingContent, &'static str> {
    // Drop the optional summary first, then advice only if it still cannot fit.
    // Keep all omission facts in the remaining notice, never in a fake path.
    let mut minimal = compact_content("", 0, count, facts);
    minimal.truncate(1);
    for content in [minimal, format::facts_only_content(count, facts)] {
        if base
            + serde_json::to_vec(&content)
                .map_err(|_| listing_presentation::DELIVERY_FAILURE)?
                .len()
            <= cap
        {
            return Ok(ListingContent {
                content,
                progress: None,
            });
        }
    }
    Err(listing_presentation::DELIVERY_FAILURE)
}

/// Attach discovery only after a final content projection has been selected.
pub(crate) fn with_discovery(presenter: ListingPresenter, root: PathBuf) -> ListingPresenter {
    Box::new(move |result| {
        let mut chosen = presenter(result)?;
        if result.is_error != Some(true) {
            let text = chosen
                .content
                .first()
                .and_then(|block| block.as_text())
                .map(|text| text.text.as_str())
                .unwrap_or_default();
            chosen.progress = Some(ToolProgressPatch {
                locations: Some(find_locations(&root, text)),
                ..Default::default()
            });
        }
        Ok(chosen)
    })
}

#[cfg(test)]
mod tests;

pub(crate) fn defer_find(server: &FsServer, args: &Value) -> bool {
    server
        .progress_location_for_args("find", args)
        .is_some_and(|root| {
            listing_presentation::decorate(|presenter| with_discovery(presenter, root))
        })
}

pub(crate) fn find_locations(root: &Path, text: &str) -> Vec<ToolProgressLocation> {
    text.lines()
        .take_while(|line| !line.is_empty() && !line.starts_with('['))
        .filter(|line| !line.starts_with("No files found"))
        .map(|line| ToolProgressLocation {
            path: root.join(line),
            line: None,
        })
        .collect()
}
