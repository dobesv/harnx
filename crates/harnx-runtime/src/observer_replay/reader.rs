//! One validated raw record cache; replacement YAML is parsed only on demand.

use super::{EntryDescriptor, EntrySource};
use crate::nats_session_log::ObserverCut;
use anyhow::{ensure, Context, Result};
use harnx_core::session::SessionLogEntry;

pub struct SourceReader {
    cut: ObserverCut,
    cached: Option<(u64, SessionLogEntry)>,
}

impl SourceReader {
    pub(super) fn new(cut: ObserverCut) -> Self {
        Self { cut, cached: None }
    }

    /// At most one raw record/edit remains cached, independent of log length.
    /// Returned payload belongs to caller; release it before resolving more
    /// groups. A large edit and one parsed replacement set the working-set floor.
    pub async fn read(&mut self, source: EntrySource) -> Result<SessionLogEntry> {
        self.cut.validate().await?;
        let seq = source.sequence();
        if !self
            .cached
            .as_ref()
            .is_some_and(|(cached, _)| *cached == seq)
        {
            // Evict before awaiting: cancellation never retains both records.
            self.cached = None;
            let entry = self.cut.read_entry(seq).await?;
            if log::log_enabled!(target: "harnx_observer_resources", log::Level::Debug) {
                let bytes = super::resources::serialized_bytes(&entry)?;
                log::debug!(target: "harnx_observer_resources", "observer_resource cache_records=1 decoded_record_bytes={bytes}");
            }
            self.cached = Some((seq, entry));
        }
        let (_, entry) = self
            .cached
            .as_ref()
            .context("Observer source cache empty")?;
        let result = match source {
            EntrySource::Raw(_) => entry.clone(),
            EntrySource::Replacement { ordinal, .. } => replacement(entry, ordinal)?,
            EntrySource::NestedReplacement {
                outer_ordinal,
                inner_ordinal,
                ..
            } => {
                let outer = replacement(entry, outer_ordinal)?;
                replacement(&outer, inner_ordinal)?
            }
        };
        self.cut.validate().await?;
        Ok(result)
    }

    /// Check source classification as well as cut identity on refetch. Callers
    /// must use descriptors belonging to this reader's owning plan.
    pub async fn read_descriptor(
        &mut self,
        descriptor: &EntryDescriptor,
    ) -> Result<SessionLogEntry> {
        let entry = self.read(descriptor.source).await?;
        // Generated IDs use the owning plan's seed; only source metadata is
        // compared here, never regenerated on refetch.
        let kind = super::descriptor::classify_kind(&entry);
        let worker_written = entry.fence_token().is_some_and(|fence| fence > 0)
            || matches!(entry, SessionLogEntry::ToolResults { .. });
        ensure!(
            kind == descriptor.kind
                && entry.timestamp() == descriptor.timestamp
                && worker_written == descriptor.worker_written,
            "Observer source descriptor changed"
        );
        Ok(entry)
    }

    // qual:api -- exposes the one-record application cache resource contract.
    pub fn cached_record_count(&self) -> usize {
        usize::from(self.cached.is_some())
    }
    pub fn clear(&mut self) {
        self.cached = None;
    }
}

fn replacement(entry: &SessionLogEntry, ordinal: usize) -> Result<SessionLogEntry> {
    let SessionLogEntry::EditEntries { replacements, .. } = entry else {
        anyhow::bail!("Observer replacement source is not an edit");
    };
    let document = replacements
        .get(ordinal)
        .context("Observer replacement document missing")?;
    serde_yaml::from_str(document).context("Observer replacement document no longer decodes")
}
