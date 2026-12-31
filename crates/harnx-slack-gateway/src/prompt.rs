// SPDX-License-Identifier: MIT OR Apache-2.0

//! From a DM to a prompt in a session.
//!
//! Handling can stop at any await, and then starts again from the top. So each step finds out
//! what an earlier run has done, and the prompt has an ID that harnx stores only once.

mod failure;
pub mod id;
mod markup;
mod message;
mod session;

use crate::{
    causes::causes,
    harnx::Harnx,
    inbox::{Attempt, DmEvent, HandleDm, Handled},
    person::{People, Person},
    records::{Records, Start, SyncRecord, ThreadRecord},
    sign::{self, SignTimings},
    slack::{Slack, SlackFailure},
};
use anyhow::{Context, Result};
use failure::Failure;
use harnx_core::session_identity::session_key;
use harnx_runtime::session_notices;
use message::Message;
use std::{future::Future, sync::Arc, time::Duration};

/// The name under which sessions send this gateway their notices.
pub const LISTENER: &str = "slack";

/// The longest that one step may take. A stuck one would keep its thread waiting for ever, and one
/// of the few places for threads.
const STEP_LIMIT: Duration = Duration::from_secs(60);

const SESSION_DELETED: &str = "_The earlier session was deleted, so this starts a new one._";
const FILES_IGNORED: &str = "I can't read files here yet, so I only used your text.";

pub struct DmHandler {
    harnx: Arc<Harnx>,
    slack: Slack,
    records: Records,
    people: Arc<People>,
    default_agent: String,
    step_limit: Duration,
}

/// The session a message goes to.
struct Target {
    record: ThreadRecord,
    /// Whether harnx has the session already.
    exists: bool,
}

impl HandleDm for DmHandler {
    async fn handle(&self, event: DmEvent, attempt: Attempt) -> Handled {
        match self.pass_on(&event).await {
            Ok(()) => Handled::Done,
            Err(failure) => self.give_up(&event, attempt, failure).await,
        }
    }
}

impl DmHandler {
    pub fn new(
        harnx: Arc<Harnx>,
        slack: Slack,
        records: Records,
        people: Arc<People>,
        default_agent: String,
    ) -> Self {
        Self {
            harnx,
            slack,
            records,
            people,
            default_agent,
            step_limit: STEP_LIMIT,
        }
    }

    // qual:test_helper
    pub fn with_step_limit(mut self, step_limit: Duration) -> Self {
        self.step_limit = step_limit;
        self
    }

    async fn pass_on(&self, event: &DmEvent) -> Result<(), Failure> {
        let reading = self.records.thread(&event.thread);
        let stored = self.step("read the thread's record", reading).await?;
        let message = match message::read(event, stored.as_ref(), &self.default_agent) {
            Ok(message) => message,
            Err(answer) => return self.answer(event, &answer).await,
        };
        let person = self.people.resolve(&event.team, &event.user);
        let finding = self.target(event, &person, &message, stored.as_ref());
        let Some(target) = finding.await? else {
            let answer = message::no_agent(&message.agent);
            return self.answer(event, &answer).await;
        };
        self.add_prompt(event, &person, target, &message.text).await
    }

    /// Find the thread's session, or pick a new one and record it. `None` when the person may not
    /// use it. Nothing is recorded then, so a mistyped name doesn't tie the thread to it.
    async fn target(
        &self,
        event: &DmEvent,
        person: &Person,
        message: &Message,
        stored: Option<&ThreadRecord>,
    ) -> Result<Option<Target>, Failure> {
        let exists = match stored {
            Some(record) => {
                let reading = self.harnx.metadata.get(&record.storage_key);
                self.step("look for the session", reading).await?.is_some()
            }
            None => false,
        };
        let checking = self.may_send(person, &message.agent, stored.filter(|_| exists));
        if !self.step("check access", checking).await? {
            return Ok(None);
        }
        let record = match stored {
            Some(record) if exists || !record.session_created => record.clone(),
            replaced => self.new_record(event, &message.agent, replaced).await?,
        };
        Ok(Some(Target { record, exists }))
    }

    async fn may_send(
        &self,
        person: &Person,
        agent: &str,
        session: Option<&ThreadRecord>,
    ) -> Result<bool> {
        match session {
            Some(record) => {
                let key = &record.storage_key;
                self.people.may_use(person, agent, key).await
            }
            None => {
                Ok(self.harnx.agent_exists(agent).await? && self.people.may_start(person, agent))
            }
        }
    }

    async fn new_record(
        &self,
        event: &DmEvent,
        agent: &str,
        replaced: Option<&ThreadRecord>,
    ) -> Result<ThreadRecord, Failure> {
        let session_id = uuid::Uuid::new_v4().simple().to_string();
        let DmEvent { user, team, ts, .. } = event.clone();
        // A reply that starts a new session stays a reply, so its prefix is still ordinary text.
        let first_message = replaced.map_or(ts, |record| record.first_message.clone());
        let record = ThreadRecord {
            agent: agent.to_owned(),
            storage_key: session_key(Some(agent), &session_id),
            session_id,
            user,
            team,
            session_created: false,
            first_message,
        };
        let writing = self.records.put_thread(&event.thread, replaced, &record);
        self.step("store the thread's record", writing).await?;
        if replaced.is_some() {
            // Not before the record, or each retry would say it again. A crash right here means
            // that nobody says it.
            self.notify(event, SESSION_DELETED).await;
        }
        Ok(record)
    }

    async fn add_prompt(
        &self,
        event: &DmEvent,
        person: &Person,
        target: Target,
        text: &str,
    ) -> Result<(), Failure> {
        // The thread may have what an older session said before this message.
        let start_at = target.exists.then(|| Start::Message(event.ts.clone()));
        let sync = SyncRecord::new(event.thread.clone(), target.record.clone(), start_at);
        // Before the session, because the sync loop removes the listener of a session that no
        // thread follows. And after it, because the loop forgets a record without a session. Both
        // before the prompt, so that the sweep looks at the session when no notice about it arrives.
        self.step("store the sync record", self.records.add_sync(&sync))
            .await?;
        let session = self.open_session(person, &target).await?;
        self.step("store the sync record", self.records.add_sync(&sync))
            .await?;
        let created = ThreadRecord {
            session_created: true,
            ..target.record.clone()
        };
        // Each message does this, so that the record of a thread in use never expires.
        let writing = self
            .records
            .put_thread(&event.thread, Some(&target.record), &created);
        self.step("store the thread's record", writing).await?;

        // Before the prompt, because a fast reply could otherwise end the status before it began.
        sign::try_set(&self.slack, &event.thread, true, &SignTimings::DEFAULT).await;
        self.enqueue(session, event, text).await?;
        self.announce(event, &target.record.storage_key).await;
        if event.has_files {
            self.notify(event, FILES_IGNORED).await;
        }
        Ok(())
    }

    /// Have a gateway follow the session. The worker does that too, but only once it runs. If both
    /// notices are lost, the sweep finds the session. So the message is done without this: handling
    /// it again could start another session with it, when this one is deleted meanwhile.
    async fn announce(&self, event: &DmEvent, storage_key: &str) {
        let harnx = &self.harnx;
        let publishing = session_notices::publish(&harnx.js, harnx.replicas, LISTENER, storage_key);
        let published = self.step("publish the session's notice", publishing).await;
        if let Err(error) = published {
            log::warn!("after the DM {}: {}", event.event_id, causes(&error));
        }
    }

    /// Say something that is the whole response to the message.
    async fn answer(&self, event: &DmEvent, text: &str) -> Result<(), Failure> {
        match self.slack.post(&event.thread, text).await {
            Err(error @ (SlackFailure::RateLimited { .. } | SlackFailure::Temporary(_))) => {
                Err(Failure::Unanswered(error))
            }
            posted => {
                log_failure(event, "post an answer", posted);
                Ok(())
            }
        }
    }

    /// Say something beside the prompt, which matters more. So nothing waits for it to work.
    async fn notify(&self, event: &DmEvent, text: &str) {
        let posted = self.slack.post(&event.thread, text).await;
        log_failure(event, "post a notice", posted);
    }

    /// Run one step, unless it takes too long.
    async fn step<T>(&self, name: &str, step: impl Future<Output = Result<T>>) -> Result<T> {
        let done = tokio::time::timeout(self.step_limit, step).await;
        done.context("it takes too long")
            .flatten()
            .with_context(|| format!("can't {name}"))
    }
}

fn log_failure<T>(event: &DmEvent, action: &str, result: Result<T, SlackFailure>) {
    if let Err(error) = result {
        log::warn!("can't {action} for the DM {}: {error}", event.event_id);
    }
}
