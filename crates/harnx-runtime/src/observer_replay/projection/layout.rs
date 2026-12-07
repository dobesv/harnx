use super::{EntryDescriptor, EntryKind, MessageGroup};
use crate::config::session::replay::ordering::{Action, Ordering, RowKind};
use anyhow::{ensure, Result};
use harnx_core::message::MessageRole;

pub(super) fn layout(
    entries: &[EntryDescriptor],
    preserve_pending: bool,
    ignore_system: bool,
) -> Result<(Vec<MessageGroup>, Vec<usize>)> {
    let mut ordering = Ordering::new(ignore_system);
    let mut groups = Vec::new();
    let mut warnings = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        append_actions(
            &mut groups,
            &mut warnings,
            ordering.accept_row(index, row_kind(entry)?),
        );
    }
    append_actions(
        &mut groups,
        &mut warnings,
        ordering.finish(preserve_pending),
    );
    Ok((groups, warnings))
}

fn row_kind(entry: &EntryDescriptor) -> Result<RowKind> {
    Ok(match &entry.kind {
        EntryKind::Message { role, .. } => {
            ensure!(*role != MessageRole::Tool, "Tool-role Message entries are no longer supported; use tool_calls/tool_results entries");
            RowKind::Message(*role)
        }
        EntryKind::Cancel | EntryKind::SubAgentStarted => RowKind::Note,
        EntryKind::ToolCalls { call_ids } => RowKind::Calls(call_ids.clone()),
        EntryKind::ToolResults { result_ids, .. } => RowKind::Results(result_ids.clone()),
        EntryKind::Clear => RowKind::Clear,
        EntryKind::Compress => RowKind::Compress,
        EntryKind::Unknown => {
            anyhow::bail!("unsupported or legacy entry found in canonical NATS transcript")
        }
        _ => RowKind::Ignore,
    })
}

fn append_actions(
    groups: &mut Vec<MessageGroup>,
    warnings: &mut Vec<usize>,
    actions: Vec<Action<usize>>,
) {
    for action in actions {
        match action {
            Action::Message(index) => groups.push(MessageGroup::Message(index)),
            Action::Round {
                calls,
                results,
                pending,
            } => groups.push(MessageGroup::Round {
                calls,
                results,
                pending,
            }),
            Action::Clear | Action::Compress(_) => groups.clear(),
            Action::Orphan {
                row,
                duplicate: false,
            } => warnings.push(row),
            _ => {}
        }
    }
}
