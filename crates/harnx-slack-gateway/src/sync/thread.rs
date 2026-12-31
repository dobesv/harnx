// SPDX-License-Identifier: MIT OR Apache-2.0

//! Following a session for one thread.

use super::{waits::Waits, writer::Writer, Halt, SyncDeps, SyncEnd};
use crate::{
    prompt::id::is_sent_since,
    records::Start,
    render::{live_text, render_entry, Output, View, SLACK_PROMPT_PREFIX},
    sign,
    slack::ThreadRef,
};
use futures_util::FutureExt;
use harnx_core::{
    event::{AgentEvent, ModelEvent, TurnEvent},
    message::MessageRole,
    session::SessionLogEntry,
};
use harnx_runtime::session_follower::{FollowItem, SessionFollower, SessionPosition};
use tokio::time::Instant;

pub struct Thread<'a> {
    pub deps: &'a SyncDeps,
    pub waits: &'a Waits<'a>,
    pub thread: ThreadRef,
    /// The storage key of the session.
    pub session: String,
    pub writer: Writer<'a>,
    pub session_url: Option<String>,
    /// Whether this replica has set Slack's sign that an agent works, in this turn.
    pub shows_processing: bool,
}

/// What to do next.
enum Next {
    Read(FollowItem),
    Flush,
    HandOver,
}

impl Thread<'_> {
    /// Show what the session does until it is idle, or another replica should go on.
    pub async fn follow(&mut self) -> Result<SyncEnd, Halt> {
        let js = self.deps.harnx.js.clone();
        let position = self.writer.seen.position.clone();
        let opening = async {
            let opened = SessionFollower::open(js, &self.session, position).await;
            opened.map_err(Halt::Session)
        };
        let mut follower = Box::pin(self.waits.on(opening)).await?;
        let begun = Instant::now();
        loop {
            match self.next(&mut follower, begun).await? {
                Next::Read(FollowItem::Live(event)) => {
                    if is_from_a_turn(&event) {
                        self.show_processing().await?;
                    }
                    if let Some(text) = live_text(&event).filter(|_| !self.is_hidden()) {
                        self.writer.live(&text);
                    }
                }
                Next::Read(FollowItem::Entry { entry, .. }) => {
                    self.read(&entry, follower.position()).await?;
                }
                Next::Read(FollowItem::Idle) => {
                    // Past the last entries too that can't be read, or the thread would seem to
                    // lack them.
                    self.writer.seen.position = follower.position();
                    self.end_reply().await?;
                    self.deps.end_sign(self.waits, &self.thread).await?;
                    return Ok(SyncEnd::Idle);
                }
                Next::Flush => self.writer.flush().await?,
                Next::HandOver => {
                    self.writer.flush().await?;
                    return Ok(SyncEnd::StoppedEarly);
                }
            }
        }
    }

    async fn next(&self, follower: &mut SessionFollower, begun: Instant) -> Result<Next, Halt> {
        let time = self.deps.timings.longest_follow;
        let is_between_passages = self.writer.is_between_passages();
        let until = begun + if is_between_passages { time } else { time * 2 };
        self.waits
            .on(async {
                tokio::select! {
                    biased;
                    () = self.waits.stopping() => Ok(Next::HandOver),
                    () = reached(self.writer.next_flush()) => Ok(Next::Flush),
                    () = tokio::time::sleep_until(until) => Ok(Next::HandOver),
                    item = follower.next() => item.map(Next::Read).map_err(Halt::Session),
                }
            })
            .await
    }

    /// Show an entry, which moves on to `position`.
    async fn read(
        &mut self,
        entry: &SessionLogEntry,
        position: SessionPosition,
    ) -> Result<(), Halt> {
        let output = self.render(entry);
        // The writer stores this once Slack has what the entry adds.
        self.writer.seen.position = position;
        match output {
            Output::Nothing => self.writer.skip(),
            Output::HandedOff { agent, session_id } => {
                let note = self.hand_off(&agent, &session_id).await?;
                self.writer.note(note).await?;
                // At once, because a crash repeats the hand-off until its position is stored.
                self.writer.end_passage().await?;
            }
            Output::Settle(text) => self.writer.settle(&text).await?,
            Output::Text(text) => {
                self.writer.note(text).await?;
                if matches!(entry, SessionLogEntry::Error { .. }) {
                    self.writer.end_passage().await?;
                }
            }
            Output::EndReply => {
                // Only one try, because the text of the next turn may be waiting. If there is none,
                // the session is idle next.
                self.end_reply().await?;
                self.try_sign(false).await?;
            }
        }
        Ok(())
    }

    fn render(&mut self, entry: &SessionLogEntry) -> Output {
        let (seen, channel) = (&mut self.writer.seen, &self.thread.channel);
        if seen.copies.is_copy(entry) {
            return Output::Nothing;
        }
        let begun_at = seen
            .start_at
            .take_if(|start| is_start(start, entry, channel));
        if self.is_hidden() {
            return Output::Nothing;
        }
        let prompt_from = match &begun_at {
            Some(Start::Handoff { from, .. }) => Some(from.as_str()),
            _ => None,
        };
        let view = View {
            own_prefix: SLACK_PROMPT_PREFIX,
            session_url: self.session_url.as_deref(),
            prompt_from,
        };
        render_entry(entry, &view)
    }

    /// Whether the thread doesn't show the session yet.
    fn is_hidden(&self) -> bool {
        self.writer.seen.start_at.is_some()
    }

    /// Set Slack's sign that an agent works, once in a turn. The thread may have been found idle
    /// since the prompt came, because no worker had taken it yet.
    async fn show_processing(&mut self) -> Result<(), Halt> {
        if !self.shows_processing {
            self.try_sign(true).await?;
        }
        self.shows_processing = true;
        Ok(())
    }

    /// End or set the sign, if Slack takes that at once.
    async fn try_sign(&self, works: bool) -> Result<(), Halt> {
        let trying = sign::try_set(
            &self.deps.slack,
            &self.thread,
            works,
            &self.deps.timings.sign,
        );
        self.waits.on(trying.map(Ok::<_, Halt>)).await
    }

    async fn end_reply(&mut self) -> Result<(), Halt> {
        self.shows_processing = false;
        self.writer.end_reply().await
    }
}

/// Whether only a running turn sends the event. A worker sends some others at any time. The turn's
/// end follows in the log, or the session is idle soon.
fn is_from_a_turn(event: &AgentEvent) -> bool {
    use AgentEvent::{Model, Tool, Turn};
    matches!(
        event,
        Turn(TurnEvent::Started)
            | Model(ModelEvent::MessageChunk { .. } | ModelEvent::ThoughtChunk { .. })
            | Tool(_)
    )
}

/// Whether a thread in `channel` shows the session from this entry on.
fn is_start(start: &Start, entry: &SessionLogEntry, channel: &str) -> bool {
    prompt_id(entry).is_some_and(|id| match start {
        Start::Message(ts) => is_sent_since(id, channel, ts),
        Start::Handoff { prompt, .. } => id == prompt,
    })
}

/// The ID of a prompt that a client added.
pub fn prompt_id(entry: &SessionLogEntry) -> Option<&str> {
    match entry {
        SessionLogEntry::Message {
            id: Some(id),
            role: MessageRole::User,
            fence_token: None,
            ..
        } => Some(id),
        _ => None,
    }
}

async fn reached(time: Option<Instant>) {
    match time {
        Some(time) => tokio::time::sleep_until(time).await,
        None => std::future::pending().await,
    }
}
