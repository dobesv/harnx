// SPDX-License-Identifier: MIT OR Apache-2.0

//! Showing the session that a session was handed off to.
//!
//! A thread stays with its session, so the other one gets a thread of its own.

use super::{thread::prompt_id, thread::Thread, Halt, SyncDeps};
use crate::{
    prompt::LISTENER,
    records::{Start, SyncRecord, ThreadRecord},
    reply::{Patience, ReplyError},
    slack::ThreadRef,
};
use anyhow::Result;
use harnx_core::session_identity::session_key;
use harnx_runtime::{nats_session_log::NatsSessionLog, nats_session_metadata::InvocationEdgeKind};

/// Where the thread's person can follow the other session.
enum Place {
    /// In no thread, because they may not use it or nobody can tell from where on to show it.
    Nowhere,
    /// In the thread of this record.
    Known(Box<SyncRecord>),
    /// In a new thread, which starts with this prompt.
    New(String),
}

impl Thread<'_> {
    /// Have a thread show the session that goes on with the work. Returns what to say here.
    ///
    /// A crash repeats this. Then the thread is there already, unless the crash came before its
    /// records. That leaves a message to which nothing is added.
    pub(super) async fn hand_off(&self, agent: &str, session_id: &str) -> Result<String, Halt> {
        let target = self.target(agent, session_id);
        let name = target.as_ref().map_or(agent, |target| &target.agent);
        let mut note = format!("_Handed off to {name}._");
        let shown_in = match target {
            Some(target) => self.show(target).await?,
            None => None,
        };
        if let Some(thread) = shown_in.filter(|thread| *thread != self.thread) {
            note += &self.thread_link(&thread).await?;
        }
        note += &self.session_link(agent, session_id);
        Ok(note)
    }

    /// The record of a thread for the session, unless that is on another cluster.
    fn target(&self, agent: &str, session_id: &str) -> Option<ThreadRecord> {
        let cluster = &self.deps.harnx.cluster;
        let agent = match agent.split_once('@') {
            Some((name, of)) => (of == cluster).then_some(name)?,
            None => agent,
        };
        Some(ThreadRecord {
            agent: agent.to_owned(),
            session_id: session_id.to_owned(),
            storage_key: session_key(Some(agent), session_id),
            user: self.writer.seen.user.clone(),
            team: self.writer.seen.team.clone(),
            session_created: true,
            ..Default::default()
        })
    }

    /// See to it that a thread follows the session. Returns that thread, if there may be one.
    async fn show(&self, target: ThreadRecord) -> Result<Option<ThreadRef>, Halt> {
        let (deps, waits) = (self.deps, self.waits);
        let looking = async {
            let found = deps.place_of(&target, &self.thread.channel, &self.session);
            let found = found.await;
            found.or_else(|error| nowhere_if_unreadable(error, &target.storage_key))
        };
        let key = target.storage_key.clone();
        let record = match waits.on(looking).await? {
            Place::Nowhere => return Ok(None),
            Place::Known(record) => *record,
            Place::New(prompt) => self.open_thread(target, prompt).await?,
        };
        // For a known thread too: whoever opened it may have died right then. And the sweep looks
        // only at records that were written lately.
        waits.on(deps.records.add_sync(&record)).await?;
        let listening = deps.harnx.metadata.add_session_listener(&key, LISTENER);
        waits.on(listening).await?;
        waits.on(deps.announce(&key)).await?;
        Ok(record.thread)
    }

    /// Start a thread for the session, and record that it belongs to it. Returns the sync record
    /// to store.
    async fn open_thread(&self, target: ThreadRecord, prompt: String) -> Result<SyncRecord, Halt> {
        let (from, agent) = (self.writer.seen.agent.clone(), &target.agent);
        let link = self.session_link(agent, &target.session_id);
        let text = format!("_Handed off from {from} to {agent}._{link}");
        let channel = &self.thread.channel;
        let mut patience = Patience::new(&self.thread, &self.deps.timings.reply);
        let call = || self.deps.slack.post_new(channel, &text);
        let posting = async {
            let posted = patience.attempt("chat.postMessage", call).await;
            posted.map_err(ReplyError::from)
        };
        let thread = ThreadRef {
            ts: self.waits.on(posting).await?,
            channel: channel.clone(),
        };
        let record = ThreadRecord {
            first_message: thread.ts.clone(),
            ..target
        };
        let writing = self.deps.records.put_thread(&thread, None, &record);
        self.waits.on(writing).await?;
        let start = Start::Handoff { prompt, from };
        Ok(SyncRecord::new(thread, record, Some(start)))
    }

    /// The note is worth more than the link, so there is only one try.
    async fn thread_link(&self, thread: &ThreadRef) -> Result<String, Halt> {
        let asking = async { Ok::<_, Halt>(self.deps.slack.permalink(thread).await) };
        let link = self.waits.on(asking).await?;
        Ok(link.map_or_else(
            |failure| {
                let ThreadRef { channel, ts } = thread;
                log::warn!("no link to the thread {channel}/{ts}: {failure}");
                String::new()
            },
            |link| format!(" [Open the thread]({link})"),
        ))
    }

    fn session_link(&self, agent: &str, session_id: &str) -> String {
        let url = self.deps.url_of(agent, session_id);
        url.map_or_else(String::new, |url| format!(" [Open the session]({url})"))
    }
}

impl SyncDeps {
    /// Where in `channel` to show the session of `target` to its person. The work came from the
    /// session `source`.
    async fn place_of(&self, target: &ThreadRecord, channel: &str, source: &str) -> Result<Place> {
        let key = &target.storage_key;
        if self.created_at(key).await?.is_none() {
            return Ok(Place::Nowhere);
        }
        let person = self.people.resolve(&target.team, &target.user);
        if !self.people.may_use(&person, &target.agent, key).await? {
            return Ok(Place::Nowhere);
        }
        let threads = self.records.sync_threads(key).await?;
        if threads.has_unreadable {
            return Ok(Place::Nowhere);
        }
        let is_here = |record: &SyncRecord| {
            let thread = record.thread.as_ref();
            thread.is_some_and(|thread| thread.channel == channel)
        };
        if let Some(known) = threads.records.into_iter().find(is_here) {
            return Ok(Place::Known(known.into()));
        }
        let prompt = self.handoff_prompt(key, source).await?;
        Ok(prompt.map_or(Place::Nowhere, Place::New))
    }

    /// The ID of the last prompt with which `source` handed work off to `target`.
    ///
    /// harnx stores it before the log of `source` says that the work was handed off. So if there is
    /// none, the session was deleted and created again.
    async fn handoff_prompt(&self, target: &str, source: &str) -> Result<Option<String>> {
        let metadata = &self.harnx.metadata;
        let log = NatsSessionLog::new(self.harnx.js.clone(), target);
        let entries = log.load_events_latest_async().await?;
        for prompt in entries
            .iter()
            .rev()
            .filter_map(|(_, entry)| prompt_id(entry))
        {
            let admission = metadata.prompt_admission(target, prompt).await?;
            let handoff = admission.filter(|admission| {
                // A prompt that joined the hand-off's turn has the same admission.
                let began_the_turn = admission.invocation_id.as_str() == prompt;
                began_the_turn && admission.edge == Some(InvocationEdgeKind::Handoff)
            });
            let Some(parent) = handoff.and_then(|handoff| handoff.parent) else {
                continue;
            };
            let id = parent.invocation_id.as_str();
            if metadata.admission(source, id).await?.is_some() {
                return Ok(Some(prompt.to_owned()));
            }
        }
        Ok(None)
    }
}

/// Nobody can tell when a log entry, or a record about the session, can't be read. That may stay so
/// until an upgrade, and the thread can't wait for that.
fn nowhere_if_unreadable(error: anyhow::Error, session: &str) -> Result<Place> {
    let is_unreadable = error.chain().any(|cause| {
        // Log entries are YAML, and records are JSON.
        cause.is::<serde_yaml::Error>() || cause.is::<serde_json::Error>()
    });
    if !is_unreadable {
        return Err(error);
    }
    // Without the error, because it can quote the entry.
    log::warn!("the session {session} was handed work but can't be read, so it gets no thread");
    Ok(Place::Nowhere)
}
