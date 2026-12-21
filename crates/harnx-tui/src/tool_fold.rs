//! Render-time folding of consecutive same-key tool calls.
//!
//! `app.transcript` keeps every call. This module classifies its rows for
//! [`harnx_core::coalesce::fold_runs`] and records which rows a folded run
//! hides: a run of N > 1 calls shows only its latest call (with a ` ×N`
//! marker) and that call's owned rows. Earlier members and their owned rows
//! render at zero height and aren't navigable, so seq numbers, delete and
//! rewind still act on real items.

use std::collections::{HashMap, HashSet};

use harnx_core::coalesce::{fold_runs, RowClass, RunMember};

use crate::types::TranscriptItem;

/// Folded runs of one transcript snapshot. Indices refer to that snapshot,
/// so recompute after the transcript changes.
#[derive(Debug, Default)]
pub(crate) struct TranscriptFold {
    /// For each row an earlier member of a folded run owns: the latest call
    /// row standing for that run.
    stand_in: Vec<Option<usize>>,
    /// Latest call index → every member of its run, in transcript order.
    runs: HashMap<usize, Vec<RunMember>>,
}

impl TranscriptFold {
    pub(crate) fn compute(transcript: &[TranscriptItem]) -> Self {
        let classes = classify(transcript);
        let mut fold = Self {
            stand_in: vec![None; transcript.len()],
            runs: HashMap::new(),
        };
        for run in fold_runs(&classes) {
            if run.members.len() < 2 {
                continue;
            }
            let latest = run.latest();
            let shown: HashSet<usize> = std::iter::once(latest.call_index)
                .chain(latest.owned_indices.iter().copied())
                .collect();
            for index in run.item_indices() {
                if !shown.contains(&index) {
                    fold.stand_in[index] = Some(latest.call_index);
                }
            }
            fold.runs.insert(latest.call_index, run.members);
        }
        fold
    }

    /// The folded row that stands for hidden row `index`, if it's hidden.
    pub(crate) fn stand_in(&self, index: usize) -> Option<usize> {
        self.stand_in.get(index).copied().flatten()
    }

    /// Whether row `index` belongs to an earlier member of a folded run.
    pub(crate) fn is_hidden(&self, index: usize) -> bool {
        self.stand_in(index).is_some()
    }

    /// Run size when `index` is the call row standing for a folded run.
    pub(crate) fn count_at(&self, index: usize) -> Option<usize> {
        self.runs.get(&index).map(Vec::len)
    }

    /// Members of the folded run that `index` stands for.
    pub(crate) fn members_at(&self, index: usize) -> Option<&[RunMember]> {
        self.runs.get(&index).map(Vec::as_slice)
    }

    /// Rows a folded run's detail lists: every member's call and owned rows.
    pub(crate) fn run_rows_at(&self, index: usize) -> impl Iterator<Item = usize> + '_ {
        self.members_at(index)
            .into_iter()
            .flatten()
            .flat_map(|member| {
                std::iter::once(member.call_index).chain(member.owned_indices.iter().copied())
            })
    }

    /// Whether row `index` is navigable once folding is applied.
    pub(crate) fn is_navigable(&self, transcript: &[TranscriptItem], index: usize) -> bool {
        !self.is_hidden(index)
            && transcript
                .get(index)
                .is_some_and(TranscriptItem::is_navigable)
    }
}

/// The ` ×N` marker drawn on a folded run's row.
pub(crate) fn fold_marker(count: usize) -> String {
    format!(" ×{count}")
}

/// Classify every row for [`fold_runs`]. Rows bind to their tool call by ID;
/// a `MarkdownLink` is appended right after its parent row and takes that
/// parent's class, so links never open or close a run on their own.
fn classify(transcript: &[TranscriptItem]) -> Vec<RowClass> {
    let mut classes: Vec<RowClass> = Vec::with_capacity(transcript.len());
    // Class a following link inherits: the owner of the last non-link row.
    let mut link_parent = RowClass::Break;
    for item in transcript {
        let class = match item {
            TranscriptItem::MarkdownLink { .. } => link_parent.clone(),
            _ => {
                let class = classify_row(item);
                link_parent = match &class {
                    RowClass::ToolCall { call_id, .. } | RowClass::Owned { call_id } => {
                        RowClass::Owned {
                            call_id: call_id.clone(),
                        }
                    }
                    RowClass::Neutral | RowClass::Break => RowClass::Break,
                };
                class
            }
        };
        classes.push(class);
    }
    classes
}

fn classify_row(item: &TranscriptItem) -> RowClass {
    let owned = |id: &Option<String>| match id {
        Some(call_id) => RowClass::Owned {
            call_id: call_id.clone(),
        },
        None => RowClass::Break,
    };
    match item {
        TranscriptItem::ToolCall {
            id: Some(call_id),
            coalesce_key,
            ..
        } => RowClass::ToolCall {
            call_id: call_id.clone(),
            key: coalesce_key.clone(),
        },
        TranscriptItem::ToolResultMarkdown { tool_call_id, .. }
        | TranscriptItem::ToolFailure { tool_call_id, .. } => owned(tool_call_id),
        TranscriptItem::SubAgentSession {
            tool_call_id,
            progress,
            ..
        } => owned(
            &tool_call_id
                .clone()
                .or_else(|| progress.as_ref()?.snapshot.tool_call_id.clone()),
        ),
        TranscriptItem::ThoughtText(_) => RowClass::Neutral,
        _ => RowClass::Break,
    }
}

#[cfg(test)]
mod tests;
