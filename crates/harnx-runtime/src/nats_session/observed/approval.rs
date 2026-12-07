//! Payload-light approval selection. Only the chosen decision/request is decoded.

use crate::nats_session::ApprovalRef;
use crate::observer_replay::{EntryKind, ReplayPlan};
use crate::{interactions::pending::selection, observer_replay::EntryDescriptor};
use anyhow::Result;
use harnx_core::session::SessionLogEntry;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct ApprovalIdentity {
    pub round: u64,
    pub request: u64,
    pub tool: String,
    pub interaction: Option<String>,
}

// qual:allow(dry, boilerplate) reason: "Native and legacy approval identities come from disjoint records; neither can use the other as a struct-update base."
pub(super) async fn pending(plan: &ReplayPlan) -> Result<Vec<ApprovalIdentity>> {
    let effective = plan.effective();
    // The worker derives native interactions from its already-effective log.
    let twice = crate::observer_replay::mutation_pass(plan, effective).await?;
    let mut pending = Vec::new();
    let mut reader = plan.reader();
    for index in selection::pending_indices(&twice) {
        let row = &twice[index];
        if let SessionLogEntry::InteractionRequested {
            tool_round_seq,
            tool_call_id,
            interaction_id,
            ..
        } = reader.read_descriptor(row).await?
        {
            pending.push(ApprovalIdentity {
                round: tool_round_seq,
                request: row.source.sequence(),
                tool: tool_call_id,
                interaction: Some(interaction_id),
            });
        }
    }
    if let Some(round) = last_orphan(effective) {
        let rows = &effective[selection::round_range(effective, round.source.sequence())];
        for row in rows {
            let EntryKind::HitlApprovalRequested { tool_call_id } = &row.kind else {
                continue;
            };
            if !contains(round, tool_call_id) || rows.iter().any(|later| {
                later.source.sequence() > row.source.sequence() && matches!(&later.kind,
                    EntryKind::HitlApprovalRequested { tool_call_id: id } | EntryKind::HitlApprovalDecision { tool_call_id: id } if id == tool_call_id)
            }) { continue; }
            pending.push(ApprovalIdentity {
                round: round.source.sequence(),
                request: row.source.sequence(),
                tool: tool_call_id.clone(),
                interaction: None,
            });
        }
    }
    Ok(pending)
}

fn last_orphan(entries: &[EntryDescriptor]) -> Option<&EntryDescriptor> {
    let (mut earlier, mut current) = (None, None);
    for row in entries {
        match row.kind {
            EntryKind::ToolCalls { .. } => {
                if current.is_some() {
                    earlier = current;
                }
                current = Some(row);
            }
            EntryKind::ToolResults { .. } | EntryKind::Cancel => current = None,
            EntryKind::Clear => {
                earlier = None;
                current = None;
            }
            _ => {}
        }
    }
    current.or(earlier)
}

pub(super) fn contains(row: &EntryDescriptor, tool: &str) -> bool {
    matches!(&row.kind, EntryKind::ToolCalls { call_ids } if call_ids.iter().any(|id| id.as_deref() == Some(tool)))
}

pub(super) fn latest_request<'a>(
    plan: &'a ReplayPlan,
    tool: &str,
) -> Option<(u64, &'a EntryDescriptor)> {
    let rows = plan.effective();
    let round = rows.iter().rposition(|row| contains(row, tool))?;
    let request = after_round(rows, round).iter().rev().find(|row| matches!(&row.kind, EntryKind::HitlApprovalRequested { tool_call_id } if tool_call_id == tool))?;
    Some((rows[round].source.sequence(), request))
}

/// Legacy pre-attempt idempotency chooses the last logical round/request,
/// even when edits give multiple rounds the same physical stamp.
pub(super) async fn already_decided(plan: &ReplayPlan, tool: &str, approved: bool) -> Result<bool> {
    let rows = plan.effective();
    let Some(round) = rows.iter().rposition(|row| contains(row, tool)) else {
        return Ok(false);
    };
    let rows = after_round(rows, round);
    let Some(request) = rows.iter().rposition(|row| matches!(&row.kind, EntryKind::HitlApprovalRequested { tool_call_id } if tool_call_id == tool)) else { return Ok(false) };
    Ok(decision_after(plan, &rows[request + 1..], tool)
        .await?
        .is_some_and(|(decided, _)| decided == approved))
}

pub(super) async fn decision(
    plan: &ReplayPlan,
    reference: &ApprovalRef,
) -> Result<Option<(bool, Option<String>)>> {
    let rows = plan.effective();
    let Some(round) = rows.iter().position(|row| {
        row.source.sequence() == reference.tool_round_seq && contains(row, &reference.tool_call_id)
    }) else {
        return Ok(None);
    };
    let rows = after_round(rows, round);
    let Some(index) = rows.iter().position(|row| row.source.sequence() == reference.request_seq && matches!(&row.kind, EntryKind::HitlApprovalRequested { tool_call_id } if tool_call_id == &reference.tool_call_id)) else { return Ok(None) };
    decision_after(plan, &rows[index + 1..], &reference.tool_call_id).await
}

async fn decision_after(
    plan: &ReplayPlan,
    rows: &[EntryDescriptor],
    tool: &str,
) -> Result<Option<(bool, Option<String>)>> {
    for row in rows {
        match &row.kind {
            EntryKind::HitlApprovalRequested { tool_call_id } if tool_call_id == tool => break,
            EntryKind::HitlApprovalDecision { tool_call_id } if tool_call_id == tool => {
                return read_decision(plan, row).await.map(Some)
            }
            _ => {}
        }
    }
    Ok(None)
}

pub(super) async fn read_decision(
    plan: &ReplayPlan,
    row: &EntryDescriptor,
) -> Result<(bool, Option<String>)> {
    let SessionLogEntry::HitlApprovalDecision { approved, note, .. } =
        plan.reader().read_descriptor(row).await?
    else {
        anyhow::bail!("approval descriptor changed")
    };
    Ok((approved, note))
}

pub(super) fn last_receipt<'a>(
    plan: &'a ReplayPlan,
    prompt: u64,
    invocation: &str,
) -> Option<(ApprovalRef, &'a EntryDescriptor)> {
    let mut round = None;
    let mut requests = std::collections::HashMap::new();
    let mut last = None;
    for row in plan
        .effective()
        .iter()
        .filter(|row| row.source.sequence() > prompt)
    {
        match &row.kind {
            EntryKind::ToolCalls { .. } => {
                round = Some(row);
                requests.clear();
            }
            EntryKind::ToolResults { .. } | EntryKind::Cancel | EntryKind::Clear => {
                round = None;
                requests.clear();
            }
            EntryKind::HitlApprovalRequested { tool_call_id } => {
                if let Some(round) = round.filter(|round| contains(round, tool_call_id)) {
                    requests.insert(
                        tool_call_id,
                        (round.source.sequence(), row.source.sequence()),
                    );
                }
            }
            EntryKind::HitlApprovalDecision { tool_call_id } => {
                if let Some((tool_round_seq, request_seq)) = requests.remove(tool_call_id) {
                    last = Some((
                        ApprovalRef {
                            invocation_id: invocation.into(),
                            tool_round_seq,
                            request_seq,
                            tool_call_id: tool_call_id.clone(),
                        },
                        row,
                    ));
                }
            }
            _ => {}
        }
    }
    last
}

pub(super) async fn parked(plan: &ReplayPlan, prompt: u64) -> Result<bool> {
    let rows = plan.effective();
    let rows = &rows[rows.partition_point(|row| row.source.sequence() <= prompt)..];
    if selection::open_rounds(rows).into_iter().any(|round| rows.iter().any(|row| matches!(row.kind,
        EntryKind::ToolCallCompleted { tool_round_seq } | EntryKind::InteractionRequested { tool_round_seq, .. } | EntryKind::SuspensionReady { tool_round_seq, .. } if tool_round_seq == round))) { return Ok(true); }
    let Some(index) = rows
        .iter()
        .rposition(|row| matches!(row.kind, EntryKind::ToolResults { .. }))
    else {
        return Ok(false);
    };
    if !matches!(
        rows[index].kind,
        EntryKind::ToolResults {
            has_handoff: true,
            ..
        }
    ) {
        return Ok(false);
    }
    let mut reader = plan.reader();
    let selected = {
        let entry = [(
            rows[index].source.sequence(),
            reader.read_descriptor(&rows[index]).await?,
        )];
        if crate::interaction_checkpoint::guard::pending_handoff(&entry).is_none() {
            return Ok(false);
        }
        let SessionLogEntry::ToolResults {
            handoff_selection, ..
        } = &entry[0].1
        else {
            anyhow::bail!("handoff descriptor changed")
        };
        handoff_selection.clone()
    };
    for row in &rows[index + 1..] {
        match row.kind {
            EntryKind::Cancel | EntryKind::Clear => return Ok(false),
            EntryKind::HandoffCommitted => {
                if let SessionLogEntry::HandoffCommitted {
                    handoff_tool_call_id,
                    ..
                } = reader.read_descriptor(row).await?
                {
                    if handoff_tool_call_id == selected {
                        return Ok(false);
                    }
                }
            }
            _ => {}
        }
    }
    Ok(true)
}

// Exact approval readers select by logical position, unlike pending readers'
// historical sequence partition. Preserve both, including edited equal stamps.
fn after_round(rows: &[EntryDescriptor], round: usize) -> &[EntryDescriptor] {
    let rows = &rows[round + 1..];
    let end = rows
        .iter()
        .position(|row| {
            matches!(
                row.kind,
                EntryKind::ToolCalls { .. }
                    | EntryKind::ToolResults { .. }
                    | EntryKind::Cancel
                    | EntryKind::Clear
            )
        })
        .unwrap_or(rows.len());
    &rows[..end]
}
