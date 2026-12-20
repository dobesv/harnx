use super::{
    observe, preflight, same_incarnation,
    stream::{LocalOutput, Next},
};
use crate::session_actor_types::SessionKey;
use crate::{
    local_observer::LocalObserver,
    session_actor_types::{SessionState, SubscribeResult},
};
use harnx_core::event::SessionEvent;
use std::{io, sync::Arc};

impl LocalOutput {
    // qual:allow(iosp) — Preparation failure is completion-only; after snapshot output starts any failure must abort the body.
    pub async fn compaction(
        &mut self,
        key: SessionKey,
        config: harnx_runtime::config::GlobalConfig,
        through_seq: Option<u64>,
        completed: SessionEvent,
    ) -> io::Result<()> {
        let config = config.read().clone();
        match self.prepare_compaction(&config, &key, through_seq).await {
            Ok((read, marker)) => {
                self.writer
                    .event(
                        crate::ag_ui::compacting_completed_event(completed, marker.as_ref()),
                        false,
                        false,
                    )
                    .await?;
                read.source()
                    .map_err(io::Error::other)?
                    .write_replacement_with_compaction(
                        &self.writer,
                        self.run.features,
                        Some(self.delivery_guard.clone()),
                        true,
                        marker,
                    )
                    .await
                    .map_err(io::Error::other)?;
                self.accept_refresh(Arc::new(read));
            }
            Err(error) => {
                log::warn!("Failed to refresh compacted transcript: {error:#}");
                self.writer
                    .event(
                        crate::ag_ui::compacting_completed_event(completed, None),
                        false,
                        true,
                    )
                    .await?;
            }
        }
        Ok(())
    }

    async fn prepare_compaction(
        &self,
        config: &crate::Config,
        key: &SessionKey,
        through_seq: Option<u64>,
    ) -> anyhow::Result<(
        LocalObserver,
        Option<crate::transcript_snapshot::SessionCompaction>,
    )> {
        self.validate_previous().await?;
        let read = LocalObserver::load(config, key, through_seq).await?;
        same_incarnation(self.previous.as_deref(), &read)?;
        let marker = read.source()?.compaction().await?;
        Ok((read, marker))
    }

    pub async fn attachments(&self, read: Arc<LocalObserver>) -> io::Result<()> {
        same_incarnation(self.previous.as_deref(), &read).map_err(io::Error::other)?;
        if let Ok(source) = read.source() {
            source
                .write_attachments(&self.writer)
                .await
                .map_err(io::Error::other)?;
            self.writer.end_unit().await?;
        }
        Ok(())
    }

    pub async fn interaction(&self, read: Arc<LocalObserver>) -> io::Result<()> {
        same_incarnation(self.previous.as_deref(), &read).map_err(io::Error::other)?;
        match read.pending_event().await {
            Ok(Some(event)) => self.writer.event(event, false, true).await?,
            Ok(None) => {}
            Err(error) => log::warn!("Failed to refresh pending interaction: {error:#}"),
        }
        Ok(())
    }

    pub async fn lagged(&mut self) -> io::Result<Next> {
        self.validate_previous().await.map_err(io::Error::other)?;
        let mut read = observe(&self.handle).await?;
        self.replace_after_lag(&mut read).await?;
        if !matches!(
            read.state,
            SessionState::Running { .. } | SessionState::Pending | SessionState::Interrupting
        ) {
            self.finish(&read.state).await?;
            return Ok(Next::Done);
        }
        Ok(Next::Continue)
    }

    async fn replace_after_lag(&mut self, read: &mut SubscribeResult) -> io::Result<()> {
        if let Some(observer) = &read.observer {
            same_incarnation(self.previous.as_deref(), observer).map_err(io::Error::other)?;
            preflight(observer).await.map_err(io::Error::other)?;
            let source = observer.source().map_err(|error| {
                io::Error::other(format!(
                    "Failed to prepare snapshot during local lag recovery: {error:#}"
                ))
            })?;
            source
                .write(
                    &self.writer,
                    self.run.features,
                    Some(self.delivery_guard.clone()),
                )
                .await
                .map_err(io::Error::other)?;
            // Queued bytes don't cover lost advisories until the complete
            // replacement and its required companion cross the delivery owner.
            self.writer.delivered().await?;
            self.accept_refresh(observer.clone());
            return Ok(());
        }
        if self.previous.is_some() {
            return Err(io::Error::other(
                "Pinned observer unavailable during lag recovery",
            ));
        }
        let snapshot = std::mem::take(&mut read.snapshot);
        if self.run.features.runtime_notes {
            for event in snapshot.live_events() {
                self.forward(event, None).await?;
            }
            return Ok(());
        }
        for event in snapshot.events_for(self.run.features) {
            self.writer.ag_ui_event(event, false, false).await?;
        }
        self.writer.end_unit().await
    }

    async fn validate_previous(&self) -> anyhow::Result<()> {
        if let Some(previous) = &self.previous {
            previous.replay.cut().validate().await?;
        }
        Ok(())
    }

    // qual:allow(complexity, error_handling) reason: "A poisoned delivery guard cannot be used to advance delivery authority; abort rather than recover corrupted lifecycle state."
    fn accept_refresh(&mut self, read: Arc<LocalObserver>) {
        self.projected_guard = self
            .delivery_guard
            .lock()
            .expect("live stream guard")
            .clone();
        self.delivered_seq = self.delivered_seq.max(read.replay.cut().retained_tail());
        self.previous = Some(read);
    }
}

#[cfg(test)]
mod tests;
