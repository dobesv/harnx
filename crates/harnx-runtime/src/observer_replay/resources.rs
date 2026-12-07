//! Inspect observer ownership without serializing a payload copy. Reported
//! bytes exclude allocator headers, Arc/control blocks and broker handles.

use super::{EntryDescriptor, EntryKind, ReplayPlan};
use std::{io, mem::size_of};

#[cfg(test)]
mod tests;

impl EntryDescriptor {
    fn dynamic_bytes(&self) -> usize {
        self.generated.message.capacity()
            + self.generated.runtime_note.capacity()
            + strings(
                &self.generated.tool_results,
                self.generated.tool_results.capacity(),
            )
            + match &self.kind {
                EntryKind::Message { id, .. } => id.as_ref().map_or(0, String::capacity),
                EntryKind::ToolCalls { call_ids } => {
                    optional_strings(call_ids, call_ids.capacity())
                }
                EntryKind::ToolResults { result_ids, .. } => {
                    optional_strings(result_ids, result_ids.capacity())
                }
                EntryKind::InteractionRequested { interaction_id, .. }
                | EntryKind::InteractionResponse { interaction_id }
                | EntryKind::HitlApprovalRequested {
                    tool_call_id: interaction_id,
                }
                | EntryKind::HitlApprovalDecision {
                    tool_call_id: interaction_id,
                }
                | EntryKind::CompactRequest {
                    compaction_id: interaction_id,
                }
                | EntryKind::CompactResult {
                    compaction_id: interaction_id,
                    ..
                } => interaction_id.capacity(),
                EntryKind::SuspensionReady { pending, .. } => strings(pending, pending.capacity()),
                EntryKind::AdmissionClosed {
                    invocation_id,
                    prompt_id,
                    closure_id,
                    ..
                } => invocation_id.capacity() + prompt_id.capacity() + closure_id.capacity(),
                _ => 0,
            }
    }
}

fn strings(values: &[String], capacity: usize) -> usize {
    capacity * size_of::<String>() + values.iter().map(String::capacity).sum::<usize>()
}
fn optional_strings(values: &[Option<String>], capacity: usize) -> usize {
    capacity * size_of::<Option<String>>()
        + values.iter().flatten().map(String::capacity).sum::<usize>()
}

/// Includes backing capacity, not only length. Descriptor identity/control
/// strings are counted; decoded history bodies cannot inhabit these types.
pub fn descriptor_bytes(rows: &[EntryDescriptor], capacity: usize) -> usize {
    capacity * size_of::<EntryDescriptor>()
        + rows
            .iter()
            .map(EntryDescriptor::dynamic_bytes)
            .sum::<usize>()
}

impl ReplayPlan {
    /// Identity/control slots within raw/effective descriptors. This overlaps
    /// metadata_bytes; spare vector capacity is counted only by that total.
    pub fn control_identity_bytes(&self) -> usize {
        self.metadata
            .raw
            .iter()
            .chain(&self.metadata.effective)
            .filter(|row| {
                !matches!(
                    row.kind,
                    EntryKind::Message { .. }
                        | EntryKind::ToolCalls { .. }
                        | EntryKind::ToolResults { .. }
                )
            })
            .map(|row| size_of::<EntryDescriptor>() + row.dynamic_bytes())
            .sum()
    }

    /// Retained raw/effective descriptor and identity/control allocations.
    pub fn metadata_bytes(&self) -> usize {
        descriptor_bytes(&self.metadata.raw, self.metadata.raw.capacity())
            + descriptor_bytes(&self.metadata.effective, self.metadata.effective.capacity())
            + self.seed.capacity()
    }
}

struct Counter(usize);
impl io::Write for Counter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 += bytes.len();
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Diagnostic payload size, not allocator-in-use. Counting serialization uses
/// no payload-sized buffer and runs only with the resource log target enabled.
pub fn serialized_bytes(value: &impl serde::Serialize) -> Result<usize, serde_json::Error> {
    let mut counter = Counter(0);
    serde_json::to_writer(&mut counter, value)?;
    Ok(counter.0)
}

/// Optional size diagnostics must not affect projection success or allocate a
/// payload copy. JSON byte counts are proxies, separate from heap sampling.
pub(super) fn report_group(message: &harnx_core::message::Message) {
    if log::log_enabled!(target: "harnx_observer_resources", log::Level::Debug) {
        if let Ok(bytes) = serialized_bytes(message) {
            log::debug!(target: "harnx_observer_resources", "observer_resource decoded_groups=1 decoded_group_bytes={bytes}");
        }
    }
}
