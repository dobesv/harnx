//! Local observer reads retain cut metadata, not reconstructed transcript payloads.

mod load;
mod state;

use crate::{session_actor_types::SessionKey, snapshot_source::SnapshotSource, Config};
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use harnx_runtime::nats_session_log::{ObserverCut, ObserverIdentityLost};
use harnx_runtime::observer_replay::{advanced, log_advance_fallback, ReplayPlan};
use std::sync::Arc;

pub(crate) struct LocalObserver {
    pub replay: Arc<ReplayPlan>,
    source: Option<SnapshotSource>,
    pub projection_error: Option<String>,
    pub base: harnx_core::session::Session,
    pub worker_active: bool,
    pub pending_prompt_admitted_at: Option<DateTime<Utc>>,
    pub pending_prompt_seq: Option<u64>,
}

impl LocalObserver {
    pub async fn load(config: &Config, key: &SessionKey, through: Option<u64>) -> Result<Self> {
        Self::load_authorized(config, key, through, None).await
    }

    pub(crate) async fn load_authorized(
        config: &Config,
        key: &SessionKey,
        through: Option<u64>,
        authorized: Option<DateTime<Utc>>,
    ) -> Result<Self> {
        let (read, cut) = load::LocalRead::capture(config, key, through, authorized).await?;
        read.finish(Box::pin(ReplayPlan::scan(cut)).await?).await
    }

    /// The same incarnation read again through a newer cut, scanning only
    /// entries after `previous`'s cut, or from the start when `previous`'s
    /// plan can't be advanced. `previous` is left as it was, so a failed
    /// advance never leaves a half-advanced plan behind. The cut is captured
    /// once; a failure to capture it, or to finish the observer, is the
    /// refresh's failure, and a cut of another incarnation is refused
    /// without reading it.
    pub(crate) async fn advance(
        previous: &LocalObserver,
        config: &Config,
        key: &SessionKey,
        authorized: Option<DateTime<Utc>>,
    ) -> Result<Self> {
        let (read, cut) = load::LocalRead::capture(config, key, None, authorized).await?;
        anyhow::ensure!(
            previous.replay.cut().identity().admits(cut.identity()),
            ObserverIdentityLost::SessionChanged
        );
        read.finish(replay_through(Some(previous), cut).await?)
            .await
    }

    /// `created_at` of the metadata incarnation this observer reads.
    pub(crate) fn incarnation(&self) -> DateTime<Utc> {
        self.replay.cut().identity().metadata_created_at
    }

    /// Subscribe-before-read callers supply the immutable attachment cut.
    /// When `previous` is an observer of the same session through an
    /// earlier cut, only the entries after that cut are read. The plan is
    /// the one a read from the start would make: it is reseeded for the new
    /// cut. Any failure to advance falls back to reading the cut from the
    /// start.
    pub(crate) async fn load_cut(
        previous: Option<&LocalObserver>,
        config: &Config,
        key: &SessionKey,
        cut: ObserverCut,
    ) -> Result<Self> {
        let (read, current) =
            load::LocalRead::capture(config, key, Some(cut.upper_sequence()), None).await?;
        let old = cut.identity();
        let new = current.identity();
        anyhow::ensure!(old.admits(new), "Observer incarnation changed");
        cut.validate().await?;
        read.finish(replay_through(previous, cut).await?).await
    }

    pub(crate) async fn from_replay(
        replay: Arc<ReplayPlan>,
        base: harnx_core::session::Session,
        worker_active: bool,
        pending_prompt_admitted_at: Option<DateTime<Utc>>,
        layout_error: Option<anyhow::Error>,
    ) -> Result<Self> {
        let pending_prompt_seq = replay.pending_prompt_sequence();
        let prepared = match layout_error {
            Some(error) => Err(error),
            None => {
                Box::pin(SnapshotSource::prepare(
                    replay.clone(),
                    worker_active,
                    !base.agent_instructions.is_empty(),
                ))
                .await
            }
        };
        let (source, projection_error) = match prepared {
            Ok(source) => (Some(source), None),
            Err(error) => (
                None,
                Some(format!("Failed to build session transcript: {error:#}")),
            ),
        };
        Ok(Self {
            replay,
            source,
            projection_error,
            base,
            worker_active,
            pending_prompt_admitted_at,
            pending_prompt_seq,
        })
    }
}

/// `previous`'s plan advanced to `cut`, or a scan of `cut` from the start.
/// The advanced plan is reseeded, so a cold actor loading the same cut hands
/// out the same message IDs.
async fn replay_through(previous: Option<&LocalObserver>, cut: ObserverCut) -> Result<ReplayPlan> {
    if let Some(previous) = previous {
        match advanced(&previous.replay, cut.clone()).await {
            Ok(replay) => return Ok(replay),
            Err(error) => log_advance_fallback("observer load", &error),
        }
    }
    Box::pin(ReplayPlan::scan(cut)).await
}

impl LocalObserver {
    /// A projection that failed may have failed on a session deleted after
    /// the scan, and only a warning records it. Check the cut then, so a
    /// caller about to cache this observer drops it instead. A projection
    /// that succeeded checked the cut itself.
    pub async fn check_failed_projection(&self) -> Result<()> {
        if self.source.is_none() {
            self.replay.cut().validate().await?;
        }
        Ok(())
    }

    pub fn source(&self) -> Result<&SnapshotSource> {
        self.source.as_ref().with_context(|| {
            self.projection_error
                .clone()
                .unwrap_or_else(|| "Observer projection missing".into())
        })
    }

    pub fn controls(&self) -> crate::snapshot_source::ControlSource<'_> {
        crate::snapshot_source::ControlSource {
            replay: &self.replay,
        }
    }

    pub fn warnings(&self, session: &str) -> Vec<String> {
        match self.source() {
            Ok(source) => match source.projection().warning_messages(session) {
                Ok(warnings) => warnings.collect(),
                Err(error) => vec![format!("Failed to load session history: {error:#}")],
            },
            Err(error) => vec![error.to_string()],
        }
    }

    /// Standalone session/get compatibility. Never cache this payload in an actor.
    pub async fn materialize(&self) -> Result<crate::transcript_snapshot::HistorySnapshot> {
        let entries = self.materialize_entries().await?;
        crate::transcript_snapshot::HistorySnapshot::from_entries(
            &entries,
            &self.base,
            self.worker_active,
        )
    }

    /// Compatibility for standalone/remote adapters only, never local follow.
    pub async fn materialize_entries(
        &self,
    ) -> Result<Vec<(u64, harnx_core::session::SessionLogEntry)>> {
        let replay = &self.replay;
        let mut reader = replay.reader();
        let mut entries = Vec::with_capacity(replay.raw().len());
        for descriptor in replay.raw() {
            entries.push((
                descriptor.source.sequence(),
                reader.read_descriptor(descriptor).await?,
            ));
        }
        Ok(entries)
    }
}
