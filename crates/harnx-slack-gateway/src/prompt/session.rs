// SPDX-License-Identifier: MIT OR Apache-2.0

//! Opening a thread's session and adding prompts to it.

use super::{id, DmHandler, Failure, Target, LISTENER};
use crate::{inbox::DmEvent, person::Person};
use anyhow::Result;
use harnx_core::{abort::create_abort_signal, session::SessionLogEntry};
use harnx_runtime::{
    nats_session_log::NatsSessionLog, NatsSession, NatsSessionConfig, SessionInitializer,
};

impl DmHandler {
    /// Open the session, creating it when it is missing. Either way it tells this gateway about
    /// its changes.
    pub(super) async fn open_session(
        &self,
        person: &Person,
        target: &Target,
    ) -> Result<NatsSession, Failure> {
        let opening = Box::pin(self.open(person, target));
        let session = self.step("open the session", opening).await?;
        if target.exists {
            // Someone may have started it elsewhere, or this gateway stopped following it.
            let store = &self.harnx.metadata;
            let adding = store.add_session_listener(&target.record.storage_key, LISTENER);
            self.step("listen to the session", adding).await?;
        }
        Ok(session)
    }

    async fn open(&self, person: &Person, target: &Target) -> Result<NatsSession> {
        let initializer = SessionInitializer::named(&target.record.agent, Default::default())
            .with_listener(LISTENER)?
            .with_user_id(&person.user_id)
            .with_user_principals(&person.principals);
        let config = NatsSessionConfig {
            cluster: self.harnx.cluster.clone(),
            initializer,
            session_id: Some(target.record.session_id.clone()),
            activation_route: self.harnx.route().await?,
        };
        NatsSession::new_with_resolved_replicas(
            config,
            self.harnx.replicas,
            self.harnx.js.client(),
            self.harnx.js.clone(),
            create_abort_signal(),
        )
        .await
    }

    /// Add the prompt, unless an earlier run did, and wake a worker. A prompt that comes during a
    /// turn joins it.
    pub(super) async fn enqueue(
        &self,
        session: NatsSession,
        event: &DmEvent,
        text: &str,
    ) -> Result<(), Failure> {
        let choosing = self.prompt_id(session.storage_key(), event);
        let id = self.step("choose the prompt's ID", choosing).await?;
        let session = session
            .with_external_admission()
            .with_admission_id(id)
            .with_steering_admission();
        let adding = Box::pin(session.enqueue_text(text));
        let added = self.step("add the prompt", adding).await?;
        added
            .into_activation_result()
            .map_err(|error| Failure::Unstarted(error.context("can't wake a worker")))?;
        Ok(())
    }

    /// The prompt's ID, the same each time the message is handled. Only an ID that harnx will
    /// never store is given up for the next one.
    async fn prompt_id(&self, storage_key: &str, event: &DmEvent) -> Result<String> {
        let first = id::first(&event.thread.channel, &event.ts);
        let mut id = first.clone();
        let mut number = 1;
        while self.missed_its_turn(storage_key, &id).await? {
            number += 1;
            id = id::later(&first, number);
        }
        Ok(id)
    }

    /// Whether the prompt was to join a turn that ended before the prompt was stored. harnx ties
    /// the ID to that turn and refuses it from then on.
    async fn missed_its_turn(&self, storage_key: &str, id: &str) -> Result<bool> {
        let metadata = &self.harnx.metadata;
        let joined = metadata.prompt_admission_binding(storage_key, id).await?;
        let Some(turn) = joined.filter(|turn| turn != id) else {
            return Ok(false);
        };
        let entries = self.log_entries(storage_key).await?;
        let active = metadata.active_admission(storage_key, &entries).await?;
        if active.is_some_and(|active| active.invocation_id.as_str() == turn) {
            return Ok(false);
        }
        // A replica that lost the thread may have stored the prompt since the log was read. The
        // turn is over now and takes no more prompts, so what the log says from here on is final.
        let entries = self.log_entries(storage_key).await?;
        let stored = prompt_ids(&entries).any(|stored| stored == id);
        Ok(!stored)
    }

    /// Whether the thread's session has the message as a prompt.
    pub(super) async fn is_stored(&self, event: &DmEvent) -> Result<bool> {
        let Some(record) = self.records.thread(&event.thread).await? else {
            return Ok(false);
        };
        let first = id::first(&event.thread.channel, &event.ts);
        let entries = self.log_entries(&record.storage_key).await?;
        let mut stored = prompt_ids(&entries);
        Ok(stored.any(|id| id::is_one_of(id, &first)))
    }

    async fn log_entries(&self, storage_key: &str) -> Result<Vec<(u64, SessionLogEntry)>> {
        let log = NatsSessionLog::new(self.harnx.js.clone(), storage_key);
        log.load_events_latest_async().await
    }
}

fn prompt_ids(entries: &[(u64, SessionLogEntry)]) -> impl Iterator<Item = &str> {
    entries.iter().filter_map(|(_, entry)| match entry {
        SessionLogEntry::Message { id, .. } => id.as_deref(),
        _ => None,
    })
}
