use super::{finish, hydrate, write_warnings, LocalRun};
use crate::{
    ag_ui::SharedLiveStreamGuard,
    ag_ui_lifecycle::LiveStreamGuard,
    local_observer::LocalObserver,
    session_actor_types::{SessionHandle, SessionState, SubscribeResult},
    sse_output::SseWriter,
};
use crate::{ag_ui_events::FirstRunState, local_events::LocalEvent};
use ag_ui_core::event::Event;
use futures_util::StreamExt;
use std::{io, sync::Arc};

pub(super) struct LocalOutput {
    pub handle: SessionHandle,
    pub writer: SseWriter,
    pub run: LocalRun,
    pub previous: Option<Arc<LocalObserver>>,
    pub delivered_seq: u64,
    pub watched_seq: Option<u64>,
    pub state: FirstRunState,
    pub projected_guard: LiveStreamGuard,
    pub delivery_guard: SharedLiveStreamGuard,
}

pub(super) enum Next {
    Event(Box<Event>, Option<crate::local_events::AdvisoryStamp>),
    Continue,
    Done,
}

impl LocalOutput {
    pub async fn run(mut self, mut subscription: SubscribeResult) -> io::Result<()> {
        self.initial(&mut subscription).await?;
        let active = crate::ag_ui_events::session_state_is_active(&subscription.state);
        if !self.run.prompted
            && (!active || matches!(subscription.state, SessionState::AwaitingApproval { .. }))
        {
            return self.finish(&subscription.state).await;
        }
        let mut events = tokio_stream::wrappers::BroadcastStream::new(subscription.events.inner);
        while let Some(item) = events.next().await {
            match self.next(item).await? {
                Next::Event(event, stamp) => {
                    if self.forward(*event, stamp).await? {
                        break;
                    }
                }
                Next::Continue => {}
                Next::Done => break,
            }
        }
        Ok(())
    }

    async fn initial(&self, subscription: &mut SubscribeResult) -> io::Result<()> {
        self.writer
            .framed(
                crate::ag_ui_sync::frame_run_boundary_event(
                    "RUN_STARTED",
                    &self.run.thread_id,
                    &self.run.run_id,
                )
                .into(),
                false,
                true,
            )
            .await?;
        self.writer
            .event(
                crate::ag_ui_attach::session_attach_boundary_event(attached_sequence(subscription)),
                false,
                true,
            )
            .await?;
        if !self.run.prompted {
            return self.hydrate_initial(subscription).await;
        }
        write_warnings(&self.writer, &subscription.history_warnings).await?;
        self.writer.end_unit().await
    }

    async fn hydrate_initial(&self, subscription: &mut SubscribeResult) -> io::Result<()> {
        if let Some(read) = &subscription.observer {
            return hydrate(read, &self.writer, self.run.features).await;
        }
        for event in std::mem::take(&mut subscription.snapshot).events_for(self.run.features) {
            self.writer.ag_ui_event(event, false, false).await?;
        }
        write_warnings(&self.writer, &subscription.history_warnings).await?;
        self.writer.end_unit().await
    }

    async fn next(
        &mut self,
        item: Result<LocalEvent, tokio_stream::wrappers::errors::BroadcastStreamRecvError>,
    ) -> io::Result<Next> {
        match item {
            Ok(LocalEvent::Event(event)) => Ok(Next::Event(Box::new(event), None)),
            Ok(LocalEvent::Advisory { event, stamp }) => {
                Ok(Next::Event(Box::new(event), Some(stamp)))
            }
            Ok(LocalEvent::Compaction {
                key,
                config,
                through_seq,
                completed,
            }) => {
                self.compaction(key, config, through_seq, completed).await?;
                Ok(Next::Continue)
            }
            Ok(LocalEvent::Attachments(read)) => {
                self.attachments(read).await?;
                Ok(Next::Continue)
            }
            Ok(LocalEvent::Interaction(read)) => {
                self.interaction(read).await?;
                Ok(Next::Continue)
            }
            Err(tokio_stream::wrappers::errors::BroadcastStreamRecvError::Lagged(_)) => {
                self.lagged().await
            }
        }
    }

    pub async fn finish(&self, state: &SessionState) -> io::Result<()> {
        if let Some(message) = self.watched_error().await? {
            return self
                .writer
                .framed(
                    crate::ag_ui_sync::frame_run_error_event(
                        &self.run.thread_id,
                        &self.run.run_id,
                        &message,
                    )
                    .into(),
                    true,
                    true,
                )
                .await;
        }
        finish(&self.writer, state, &self.run.thread_id, &self.run.run_id).await
    }

    async fn watched_error(&self) -> io::Result<Option<String>> {
        let Some(read) = &self.previous else {
            return Ok(None);
        };
        let prompt = if let Some(id) = &self.run.watched_message {
            read.replay.raw().iter().find_map(|row| match &row.kind {
                harnx_runtime::observer_replay::EntryKind::Message {
                    id: Some(found),
                    role,
                    ..
                } if role.is_user()
                    && crate::ag_ui_sync::wire_message_id(found).to_string() == *id =>
                {
                    Some(row.source.sequence())
                }
                _ => None,
            })
        } else {
            self.watched_seq
        };
        match prompt {
            Some(prompt) => read
                .replay
                .terminal_error_for_prompt(prompt)
                .await
                .map_err(io::Error::other),
            None => Ok(None),
        }
    }
}

pub(super) fn attached_sequence(subscription: &SubscribeResult) -> u64 {
    subscription
        .observer
        .as_ref()
        .map_or(0, |read| read.replay.cut().retained_tail())
}
