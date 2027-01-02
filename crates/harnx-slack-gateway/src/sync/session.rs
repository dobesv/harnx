// SPDX-License-Identifier: MIT OR Apache-2.0

//! Whether the session a thread follows is still the one it followed before.

use super::{thread::Thread, waits::Waits, writer::Writer, Halt, SyncDeps, SyncEnd};
use crate::{
    causes::causes,
    metrics,
    prompt::LISTENER,
    records::{SyncRecord, SyncThreads, ThreadRecord},
    reply::Reply,
    sign,
    slack::ThreadRef,
};
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use futures_util::FutureExt;
use harnx_core::session_identity::session_key;
use harnx_runtime::{
    session_follower::LogEndedError,
    web_url::{agent_display_ref, session_url},
};

impl SyncDeps {
    /// When the session was created, or `None` if it isn't there.
    pub(super) async fn created_at(&self, storage_key: &str) -> Result<Option<DateTime<Utc>>> {
        let record = self.harnx.metadata.get(storage_key).await?;
        Ok(record.map(|record| record.metadata.created_at))
    }

    /// End the notices of a session that no thread follows. Returns the threads that began to
    /// follow it meanwhile.
    pub(super) async fn stop_listening(&self, session: &str) -> Result<SyncThreads> {
        let metadata = &self.harnx.metadata;
        if metadata.get(session).await?.is_none() {
            return Ok(SyncThreads::default());
        }
        metadata.remove_session_listener(session, LISTENER).await?;
        // A message may have come in between, and its thread counts on the listener.
        let threads = self.records.sync_threads(session).await?;
        if !threads.is_empty() {
            metadata.add_session_listener(session, LISTENER).await?;
        }
        Ok(threads)
    }

    /// End Slack's sign that an agent works.
    pub(super) async fn end_sign(&self, waits: &Waits<'_>, thread: &ThreadRef) -> Result<(), Halt> {
        let ending = sign::end(&self.slack, thread, &self.timings.sign);
        waits.on(ending.map(Ok::<_, Halt>)).await
    }

    /// The session in the web UI. An agent without `@` is on this gateway's cluster.
    pub(super) fn url_of(&self, agent: &str, session_id: &str) -> Option<String> {
        let base = self.web_url.as_ref()?;
        let agent = if agent.contains('@') {
            agent.to_owned()
        } else {
            agent_display_ref(agent, &self.harnx.cluster, None)
        };
        Some(session_url(base, &agent, session_id))
    }
}

/// A thread and its session, while this replica has the lease on them.
pub struct Following<'a> {
    pub deps: &'a SyncDeps,
    pub waits: &'a Waits<'a>,
    /// To call when Slack has taken text or rows and a record says so.
    pub got_on: &'a (dyn Fn() + Sync),
}

impl Following<'_> {
    /// Follow the session for the thread that `record` names.
    pub async fn run(&self, record: &SyncRecord) -> Result<SyncEnd, Halt> {
        // Another replica may have written it since `record` was read.
        let reading = self.deps.records.sync(record);
        let Some(mut record) = self.waits.on(reading).await? else {
            return Ok(SyncEnd::ThreadGone);
        };
        if record.message.is_some() || !record.passage.is_empty() {
            metrics::takeover();
        }
        let mut log_ended = false;
        loop {
            let key = session_key(Some(&record.agent), &record.session_id);
            let Some(created_at) = self.waits.on(self.deps.created_at(&key)).await? else {
                return self.forget_session(&record, &key).await;
            };
            // It can be missing after a failure. Nothing is written when it's there.
            let metadata = &self.deps.harnx.metadata;
            let listening = metadata.add_session_listener(&key, LISTENER);
            self.waits.on(listening).await?;
            let known = record.session_created_at;
            if log_ended || known.is_some_and(|known| known != created_at) {
                record = self.start_over(record, created_at).await?;
            }
            let mut thread = self.thread(record, key, created_at)?;
            let halt = match thread.follow().await {
                Ok(end) => return self.conclude(&thread, end).await,
                Err(halt) => halt,
            };
            let ended_now = matches!(&halt, Halt::Session(error) if error.is::<LogEndedError>());
            if log_ended || !ended_now {
                return self.give_up(thread, halt).await;
            }
            log_ended = true;
            record = thread.writer.stored().clone();
        }
    }

    fn thread(
        &self,
        record: SyncRecord,
        key: String,
        created_at: DateTime<Utc>,
    ) -> Result<Thread<'_>> {
        let thread = thread_of(&record)?;
        let session_url = self.deps.url_of(&record.agent, &record.session_id);
        let mut writer = Writer::new(self, thread.clone(), record);
        writer.start(created_at);
        Ok(Thread {
            deps: self.deps,
            waits: self.waits,
            thread,
            session: key,
            writer,
            session_url,
            shows_processing: false,
        })
    }

    async fn conclude(&self, thread: &Thread<'_>, end: SyncEnd) -> Result<SyncEnd, Halt> {
        if end == SyncEnd::ThreadGone {
            self.forget(thread.writer.stored()).await?;
        }
        Ok(end)
    }

    /// Find out what an interruption means.
    async fn give_up(&self, mut thread: Thread<'_>, halt: Halt) -> Result<SyncEnd, Halt> {
        match halt {
            Halt::ThreadGone => self.conclude(&thread, SyncEnd::ThreadGone).await,
            Halt::Session(error) => {
                let created_at = self.waits.on(self.deps.created_at(&thread.session)).await?;
                if created_at.is_some() {
                    return Err(Halt::Failed(error));
                }
                let record = thread.writer.stored().clone();
                self.forget_session(&record, &thread.session).await
            }
            Halt::Slack(_) | Halt::OutOfTime => {
                if let Err(Halt::Failed(error)) = thread.writer.save_last().await {
                    log::warn!("a thread's progress was not saved: {}", causes(&error));
                }
                Err(halt)
            }
            Halt::LeaseLost | Halt::Failed(_) => Err(halt),
        }
    }

    /// Follow a session from its first entry that was created again under the same name.
    async fn start_over(
        &self,
        old: SyncRecord,
        created_at: DateTime<Utc>,
    ) -> Result<SyncRecord, Halt> {
        let new = SyncRecord {
            session_created_at: Some(created_at),
            ..first_record(&old)
        };
        self.leave_message(&old).await?;
        let saving = self.deps.records.put_sync(&old, &new);
        self.waits.on(saving).await?;
        Ok(new)
    }

    async fn forget_session(&self, record: &SyncRecord, key: &str) -> Result<SyncEnd, Halt> {
        self.leave_message(record).await?;
        self.forget(record).await?;
        if self.waits.on(self.deps.created_at(key)).await?.is_none() {
            let thread = thread_of(record)?;
            let owner = self.waits.on(self.deps.records.thread(&thread)).await?;
            match owner.filter(|owner| owner.storage_key != key) {
                // A message has started a session in place of this one. Whoever follows it knows
                // whether its agent works, and ends the sign if not.
                Some(ThreadRecord { storage_key, .. }) => {
                    self.waits.on(self.deps.announce(&storage_key)).await?;
                }
                None => self.deps.end_sign(self.waits, &thread).await?,
            }
            return Ok(SyncEnd::SessionGone);
        }
        // A message has just created it, maybe without noticing that the record went away.
        let new = first_record(record);
        self.waits.on(self.deps.records.add_sync(&new)).await?;
        Ok(SyncEnd::StoppedEarly)
    }

    async fn forget(&self, record: &SyncRecord) -> Result<(), Halt> {
        self.waits.on(self.deps.records.forget_sync(record)).await
    }

    /// Finish the message of a session that is gone. Slack does it too, only later.
    async fn leave_message(&self, record: &SyncRecord) -> Result<(), Halt> {
        let SyncRecord {
            user,
            team,
            message,
            mut rows,
            ..
        } = record.clone();
        rows.end_turn();
        let slack = self.deps.slack.clone();
        let mut reply = Reply::new(slack, thread_of(record)?, user, team, message);
        reply.set_rows(rows);
        let leaving = reply.leave(true).map(Ok::<_, Halt>);
        self.waits.on(leaving).await
    }
}

fn thread_of(record: &SyncRecord) -> Result<ThreadRef> {
    record.thread.clone().context("the record has no thread")
}

/// The record of a thread that hasn't shown anything of the session.
fn first_record(record: &SyncRecord) -> SyncRecord {
    let record = record.clone();
    SyncRecord {
        thread: record.thread,
        user: record.user,
        team: record.team,
        agent: record.agent,
        session_id: record.session_id,
        ..Default::default()
    }
}
