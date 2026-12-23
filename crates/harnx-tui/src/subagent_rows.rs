//! Stable placement of sub-agent rows within their originating tool blocks.

use crate::types::{
    MonitoredSessionKey, SubAgentInvocationProgress, SubAgentStatus, TranscriptItem, Tui,
};
use harnx_core::event::SubAgentProgress;

pub(super) struct RowUpdate {
    pub key: MonitoredSessionKey,
    pub status: SubAgentStatus,
    pub invocation_id: Option<String>,
    pub progress: Option<SubAgentInvocationProgress>,
}

/// What an update did to a sub-agent's transcript row.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RowChange {
    /// The row already holds a terminal snapshot, which nothing reopens.
    Rejected,
    Updated,
    Created(usize),
    Relocated {
        from: usize,
        to: usize,
    },
}

pub(super) enum TranscriptEdit {
    Splice {
        replaced: std::ops::Range<usize>,
        added: usize,
    },
    Move {
        from: usize,
        to: usize,
    },
}

impl TranscriptEdit {
    fn rebase(&self, index: usize) -> usize {
        match self {
            Self::Move { from, to } if index == *from => *to,
            Self::Move { from, to } => {
                let after_removal = index - usize::from(index > *from);
                after_removal + usize::from(after_removal >= *to)
            }
            Self::Splice { replaced, added } if index >= replaced.end => {
                index - replaced.len() + added
            }
            Self::Splice { replaced, added } if index >= replaced.start => {
                replaced.start + (index - replaced.start).min(added.saturating_sub(1))
            }
            Self::Splice { .. } => index,
        }
    }
}

/// Include the call's links and result, without crossing into later activity.
pub(super) fn tool_block_end(
    transcript: &[TranscriptItem],
    tool_call_id: Option<&str>,
) -> Option<usize> {
    let id = tool_call_id?;
    let call = transcript.iter().rposition(|item| {
        matches!(item,
            TranscriptItem::ToolCall { id: Some(current), .. } if current == id
        )
    })?;
    Some(
        call + 1
            + transcript[call + 1..]
                .iter()
                .take_while(|item| {
                    matches!(
                        item,
                        TranscriptItem::MarkdownLink { .. }
                            | TranscriptItem::ToolResultMarkdown { .. }
                            | TranscriptItem::SubAgentSession { .. }
                    )
                })
                .count(),
    )
}

pub(super) fn has_visible_origin(
    transcript: &[TranscriptItem],
    snapshot: &SubAgentProgress,
) -> bool {
    transcript.iter().any(|item| {
        matches!(item,
            TranscriptItem::SubAgentSession { invocation_id: Some(id), .. }
                if id == &snapshot.invocation_id
        )
    }) || tool_block_end(transcript, snapshot.tool_call_id.as_deref()).is_some()
}

impl Tui {
    /// Preserve selections and streaming targets when a child row/reply is
    /// inserted into an earlier tool block, in either the root or a child.
    pub(super) fn rebase_subagent_transcript_indices(
        &mut self,
        parent: Option<&MonitoredSessionKey>,
        edit: TranscriptEdit,
    ) {
        let indices = match parent {
            Some(parent) => {
                let Some(state) = self.app.monitored_sessions.get_mut(parent) else {
                    return;
                };
                vec![&mut state.transcript_focus, &mut state.streamed_text_idx]
            }
            None => vec![
                &mut self.app.transcript_focus,
                &mut self.app.transcript_selection_anchor,
                &mut self.app.main_streamed_text_idx,
                &mut self.app.streamed_text_idx,
            ],
        };
        for index in indices.into_iter().flatten() {
            *index = edit.rebase(*index);
        }
    }
}

pub(super) fn upsert_invocation(
    transcript: &mut Vec<TranscriptItem>,
    update: RowUpdate,
    invocation_id: String,
) -> RowChange {
    let existing = transcript
        .iter()
        .position(|item| {
            matches!(item, TranscriptItem::SubAgentSession { invocation_id: Some(id), .. } if id == &invocation_id)
        })
        .or_else(|| claim_restored_row(transcript, &update, &invocation_id));
    if let Some(index) = existing {
        return update_invocation(transcript, index, update);
    }
    let position = update
        .progress
        .as_ref()
        .and_then(|progress| tool_block_end(transcript, progress.snapshot.tool_call_id.as_deref()))
        .unwrap_or(transcript.len());
    let tool_call_id = update
        .progress
        .as_ref()
        .and_then(|progress| progress.snapshot.tool_call_id.clone());
    transcript.insert(
        position,
        TranscriptItem::SubAgentSession {
            key: update.key,
            status: update.status,
            invocation_id: Some(invocation_id),
            progress: update.progress,
            tool_call_id,
        },
    );
    RowChange::Created(position)
}

/// A row rebuilt from a result that names only the child has no invocation
/// yet. The first snapshot from the call that owns the row supplies it.
fn claim_restored_row(
    transcript: &mut [TranscriptItem],
    update: &RowUpdate,
    claimed_by: &str,
) -> Option<usize> {
    let call = update.progress.as_ref()?.snapshot.tool_call_id.as_deref()?;
    let index = transcript.iter().position(|item| {
        matches!(item,
            TranscriptItem::SubAgentSession {
                key,
                invocation_id: None,
                tool_call_id: Some(owner),
                ..
            } if key == &update.key && owner == call
        )
    })?;
    if let TranscriptItem::SubAgentSession { invocation_id, .. } = &mut transcript[index] {
        *invocation_id = Some(claimed_by.to_string());
    }
    Some(index)
}

fn update_invocation(
    transcript: &mut Vec<TranscriptItem>,
    index: usize,
    update: RowUpdate,
) -> RowChange {
    let TranscriptItem::SubAgentSession {
        status, progress, ..
    } = &mut transcript[index]
    else {
        unreachable!()
    };
    if progress
        .as_ref()
        .is_some_and(SubAgentInvocationProgress::is_terminal)
    {
        return settled_rebind(transcript, index, update);
    }
    // A first preview may lack correlation; bind it once a later snapshot
    // supplies the call ID.
    let needs_origin = progress
        .as_ref()
        .is_none_or(|p| p.snapshot.tool_call_id.is_none());
    *status = update.status;
    if update.progress.is_some() {
        *progress = update.progress;
    }
    let watcher = progress
        .as_ref()
        .and_then(|p| p.snapshot.tool_call_id.clone());
    if !(needs_origin || is_later_watcher(transcript, index, watcher.as_deref())) {
        return RowChange::Updated;
    }
    rebind_to_watcher(transcript, index, watcher)
}

/// Nothing reopens a settled invocation, but a later wait on it (another
/// `session_wait` after the child finished) takes the row over, so the row
/// follows that wait like the history rebuild places it. Its snapshot stays.
fn settled_rebind(
    transcript: &mut Vec<TranscriptItem>,
    index: usize,
    update: RowUpdate,
) -> RowChange {
    let watcher = update
        .progress
        .filter(SubAgentInvocationProgress::is_terminal)
        .and_then(|p| p.snapshot.tool_call_id);
    if !is_later_watcher(transcript, index, watcher.as_deref()) {
        return RowChange::Rejected;
    }
    rebind_to_watcher(transcript, index, watcher)
}

/// Whether `watcher` is a call issued after the row, such as the next
/// `session_wait` on the same prompt. A late snapshot from an earlier call
/// never pulls the row back up.
fn is_later_watcher(transcript: &[TranscriptItem], index: usize, watcher: Option<&str>) -> bool {
    let owner = match &transcript[index] {
        TranscriptItem::SubAgentSession { tool_call_id, .. } => tool_call_id.as_deref(),
        _ => None,
    };
    watcher.is_some_and(|id| {
        Some(id) != owner
            && transcript.iter().rposition(|item| {
                matches!(item, TranscriptItem::ToolCall { id: Some(call), .. } if call == id)
            }) > Some(index)
    })
}

/// The row belongs to the call that last watched it: take that call as owner
/// and move the row to the end of its block, so it always follows the call
/// (and a folded run's latest wait) like the history rebuild places it.
fn rebind_to_watcher(
    transcript: &mut Vec<TranscriptItem>,
    index: usize,
    watcher: Option<String>,
) -> RowChange {
    let position = tool_block_end(transcript, watcher.as_deref());
    if let TranscriptItem::SubAgentSession { tool_call_id, .. } = &mut transcript[index] {
        if watcher.is_some() {
            *tool_call_id = watcher;
        }
    }
    let Some(position) = position else {
        return RowChange::Updated;
    };
    let to = position - usize::from(position > index);
    if to == index {
        return RowChange::Updated;
    }
    let row = transcript.remove(index);
    transcript.insert(to, row);
    RowChange::Relocated { from: index, to }
}

pub(super) fn upsert_legacy(transcript: &mut Vec<TranscriptItem>, update: RowUpdate) -> RowChange {
    let latest_tool = transcript
        .iter()
        .rposition(|item| matches!(item, TranscriptItem::ToolCall { .. }));
    let latest_row = transcript.iter().rposition(
        |item| matches!(item, TranscriptItem::SubAgentSession { key, .. } if key == &update.key),
    );
    let row_follows_tool = latest_row.is_some_and(|row| latest_tool.is_none_or(|tool| row > tool));
    if row_follows_tool {
        update_legacy_status(transcript, latest_row, update.status);
        return RowChange::Updated;
    }
    transcript.push(TranscriptItem::SubAgentSession {
        key: update.key,
        status: update.status,
        invocation_id: None,
        progress: None,
        tool_call_id: None,
    });
    RowChange::Created(transcript.len() - 1)
}

fn update_legacy_status(
    transcript: &mut [TranscriptItem],
    row: Option<usize>,
    status: SubAgentStatus,
) {
    let Some(TranscriptItem::SubAgentSession {
        status: row_status, ..
    }) = row.and_then(|row| transcript.get_mut(row))
    else {
        return;
    };
    *row_status = status;
}
