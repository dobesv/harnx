//! Settled canonical groups. Planning retains references, never queued bodies.

mod layout;
mod view;

pub(crate) use view::mutation_pass;

use super::{EntryDescriptor, EntryKind, EntrySource, GeneratedIds, ReplayPlan, SourceReader};
use crate::config::session::replay::assembly;
use anyhow::{Context, Result};
use harnx_core::{message::Message, model::Model};
use std::sync::Arc;

#[derive(Clone, Copy, Debug)]
pub enum MessageGroup {
    Message(usize),
    Round {
        calls: usize,
        results: Option<usize>,
        pending: bool,
    },
}

#[derive(Clone)]
pub struct ProjectionPlan {
    replay: Arc<ReplayPlan>,
    groups: Vec<MessageGroup>,
    entries: Vec<EntryDescriptor>,
    preserve_pending: bool,
    ignore_system: bool,
}

pub struct ProjectedGroup {
    pub message: Message,
    pub generated: GeneratedIds,
    pub source: EntrySource,
    /// Classified from the original Message identity or a durable synthesized
    /// note variant, before ID normalization. Display only, never admission.
    pub is_runtime_note: bool,
}

impl ProjectionPlan {
    /// Resolve Clear and all round boundaries before any irreversible output.
    /// `ignore_system` is the canonical nonempty-agent-instructions predicate.
    pub async fn prepare(
        replay: Arc<ReplayPlan>,
        preserve_pending: bool,
        ignore_system: bool,
    ) -> Result<Self> {
        let entries = view::snapshot_entries(&replay).await?;
        let (groups, _) = layout::layout(&entries, preserve_pending, ignore_system)?;
        Ok(Self {
            replay,
            entries,
            groups,
            preserve_pending,
            ignore_system,
        })
    }

    // qual:allow(dry, boilerplate) reason: "read-only access preserves fixed-cut layout invariants"
    pub fn entries(&self) -> &[EntryDescriptor] {
        &self.entries
    }

    // qual:allow(dry, boilerplate) reason: "read-only access preserves fixed-cut layout invariants"
    pub fn replay(&self) -> &Arc<ReplayPlan> {
        &self.replay
    }
    // qual:allow(dry, boilerplate) reason: "read-only access preserves fixed-cut layout invariants"
    pub fn groups(&self) -> &[MessageGroup] {
        &self.groups
    }
    // qual:allow(dry, boilerplate) reason: "prefix fallback must preserve the original replay options"
    pub fn preserve_pending(&self) -> bool {
        self.preserve_pending
    }
    // qual:allow(dry, boilerplate) reason: "prefix fallback must preserve the original replay options"
    pub fn ignore_system(&self) -> bool {
        self.ignore_system
    }
    /// Warnings come from full worker replay, not the displayed default view.
    /// Format lazily: neither warning bodies nor a second transcript are retained.
    pub fn warning_messages<'a>(
        &'a self,
        name: &'a str,
    ) -> Result<impl Iterator<Item = String> + 'a> {
        self.replay.validate_canonical()?;
        let (_, warnings) = layout::layout(
            self.replay.effective(),
            self.preserve_pending,
            self.ignore_system,
        )?;
        Ok(warnings.into_iter().map(move |index| {
            assembly::orphan_warning(
                self.replay.effective()[index].source.sequence() as usize,
                name,
            )
        }))
    }

    /// Allocations owned by projection layout, excluding its shared replay plan.
    pub fn metadata_bytes(&self) -> usize {
        super::resources::descriptor_bytes(&self.entries, self.entries.capacity())
            + self.groups.capacity() * std::mem::size_of::<MessageGroup>()
    }

    pub fn reader(&self) -> SourceReader {
        self.replay.reader()
    }

    /// Owns only this settled message/round. Drop it before fetching the next.
    /// The final identity validation stages all constituent records together.
    pub async fn read_group(
        &self,
        group: MessageGroup,
        reader: &mut SourceReader,
    ) -> Result<ProjectedGroup> {
        let result = Self::read_from(&self.entries, group, reader).await?;
        super::resources::report_group(&result.message);
        Ok(result)
    }

    async fn read_from(
        entries: &[EntryDescriptor],
        group: MessageGroup,
        reader: &mut SourceReader,
    ) -> Result<ProjectedGroup> {
        let (index, results, pending) = match group {
            MessageGroup::Message(index) => (index, None, None),
            MessageGroup::Round {
                calls,
                results,
                pending,
            } => (calls, results, Some(pending)),
        };
        let descriptor = &entries[index];
        let seq = usize::try_from(descriptor.source.sequence())?;
        let entry = reader.read_descriptor(descriptor).await?;
        let mut message = if let Some(pending) = pending {
            let result = if let Some(index) = results {
                Some(reader.read_descriptor(&entries[index]).await?)
            } else {
                None
            };
            let mut message = assembly::round(seq, entry, result, pending)?;
            // Synthetic lost/pending messages get a replay-generated persisted ID.
            if results.is_none() {
                message.id = Some(descriptor.generated.message.clone());
            }
            message
        } else {
            let mut message = assembly::message(seq, entry)?;
            if matches!(
                descriptor.kind,
                EntryKind::Cancel | EntryKind::SubAgentStarted
            ) {
                message.id = Some(descriptor.generated.runtime_note.clone());
            }
            message
        };
        let is_runtime_note = descriptor.is_display_runtime_note(&message.content);
        // ID-less ordinary messages use the assigned cut identity. Successful
        // tool rounds keep None so their existing seq-based call IDs stay intact.
        if message.id.is_none() && !matches!(group, MessageGroup::Round { .. }) {
            message.id = Some(descriptor.generated.message.clone());
        }
        Ok(ProjectedGroup {
            message,
            generated: descriptor.generated.clone(),
            source: descriptor.source,
            is_runtime_note,
        })
    }

    /// Estimate exactly the canonical view, including the special last-message
    /// think-tag rule. No page-local totals and no retained previous payload.
    // qual:allow(iosp) — Fold released groups with the canonical last-message rule, then apply provider accounting.
    pub async fn context_tokens(&self, model: &Model) -> Result<usize> {
        self.replay.validate_canonical()?;
        let (groups, _) = layout::layout(
            self.replay.effective(),
            self.preserve_pending,
            self.ignore_system,
        )?;
        let mut reader = self.reader();
        let mut estimate = 0;
        let mut last_is_user = false;
        for (index, group) in groups.iter().enumerate() {
            let group = Self::read_from(self.replay.effective(), *group, &mut reader).await?;
            estimate += Model::message_tokens(&group.message, index + 1 == groups.len());
            last_is_user = group.message.role.is_user();
        }
        let estimate = Model::total_tokens_from_parts(groups.len(), estimate, last_is_user);
        Ok(self
            .replay
            .metadata()
            .context_tokens
            .as_ref()
            .filter(|count| count.session_model == model.id())
            .map_or(estimate, |count| count.with_message_delta(estimate)))
    }

    /// Targeted payload access for raw controls without a second transcript.
    pub async fn read_source(
        &self,
        source: EntrySource,
        reader: &mut SourceReader,
    ) -> Result<harnx_core::session::SessionLogEntry> {
        let descriptor = self
            .replay
            .raw()
            .iter()
            .chain(self.replay.effective())
            .chain(&self.entries)
            .find(|entry| entry.source == source)
            .context("Unknown observer source")?;
        reader.read_descriptor(descriptor).await
    }
}

impl EntryDescriptor {
    /// Web-only presentation provenance, independent of generated message IDs
    /// and the broader `is_context` admission/ordering classification.
    pub(super) fn is_display_runtime_note(
        &self,
        content: &harnx_core::message::MessageContent,
    ) -> bool {
        match &self.kind {
            EntryKind::Message { id, role, .. } => {
                harnx_core::runtime_note::is_display_runtime_note(id.as_deref(), role, content)
            }
            EntryKind::Cancel | EntryKind::SubAgentStarted => true,
            _ => false,
        }
    }
}
