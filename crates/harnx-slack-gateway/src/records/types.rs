// SPDX-License-Identifier: MIT OR Apache-2.0

//! What the records say. Replicas of two versions can run at the same time, so a field that is
//! added later needs a default.

use crate::{
    render::CopyFilter,
    reply::Place,
    rows::{RowStatus, Rows},
    slack::ThreadRef,
};
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use harnx_core::session_identity::session_key;
use harnx_runtime::session_follower::SessionPosition;
use serde::{Deserialize, Serialize};

/// The session a thread belongs to.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThreadRecord {
    pub agent: String,
    pub session_id: String,
    pub storage_key: String,
    pub user: String,
    pub team: String,
    /// Whether the session was there once. If it is missing now, someone deleted it.
    pub session_created: bool,
    /// The `ts` of the message that picked the agent. When it is handled again, its prefix is
    /// still not part of the prompt. A session that replaces a deleted one keeps this.
    pub first_message: String,
}

/// How far a thread has followed a session.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncRecord {
    pub thread: Option<ThreadRef>,
    pub user: String,
    pub team: String,
    pub agent: String,
    pub session_id: String,
    pub position: SessionPosition,
    /// `None` until the session was first followed.
    pub session_created_at: Option<DateTime<Utc>>,
    /// The Slack message that is being written.
    pub message: Option<OpenMessage>,
    /// What was sent of the unfinished passage.
    pub passage: String,
    /// The rows that the turn should have, up to `position`. Slack may not have them yet: `message`
    /// says what it has.
    pub rows: Rows,
    /// Where the thread starts to show the session. `None` shows all that follows `position`.
    pub start_at: Option<Start>,
    pub copies: CopyFilter,
}

/// The prompt with which a thread starts to show its session.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Start {
    /// The first one from a Slack message that was sent at this `ts` or later.
    Message(String),
    /// The one with this ID, which the agent `from` wrote.
    Handoff { prompt: String, from: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OpenMessage {
    pub ts: String,
    pub started_at: DateTime<Utc>,
    /// Of text. 0 while it has only rows.
    pub sent_chars: usize,
    /// The person pressed Stop. The rest of the turn's text is dropped.
    #[serde(default)]
    pub stopped: bool,
    /// It takes no more text. It is kept for its `place` until another message has started.
    #[serde(default)]
    pub ended: bool,
    /// Where its text leaves off, with text that needed no other message. While it has only rows,
    /// where the message before it left off.
    #[serde(default)]
    pub place: Place,
    /// The rows it has, at most 50, and those with [`ShownRow::earlier`]. Once it has ended, only
    /// the latter.
    #[serde(default)]
    pub rows: Vec<ShownRow>,
}

/// What Slack has accepted of a row.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ShownRow {
    pub id: String,
    pub title: String,
    pub status: RowStatus,
    /// How many bytes of the details Slack has.
    pub details: usize,
    pub has_link: bool,
    /// It was running like this when an earlier message was finished, and this one doesn't have
    /// it. It comes here when it changes.
    #[serde(default)]
    pub earlier: bool,
}

impl SyncRecord {
    /// The record of a thread that hasn't followed its session yet. The sync loop fills in the
    /// rest.
    pub fn new(thread: ThreadRef, owner: ThreadRecord, start_at: Option<Start>) -> Self {
        Self {
            thread: Some(thread),
            user: owner.user,
            team: owner.team,
            agent: owner.agent,
            session_id: owner.session_id,
            start_at,
            ..Default::default()
        }
    }

    pub(super) fn key(&self) -> Result<String> {
        let thread = self.thread.as_ref().context("the record has no thread")?;
        let session = session_key(Some(&self.agent), &self.session_id);
        Ok(format!("sync.{session}.{}", thread.subject_tokens()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Replicas of the next version may write fields that this one doesn't know, and the other way
    /// round.
    #[test]
    fn a_sync_record_of_another_version_can_be_read() {
        let record: SyncRecord = serde_json::from_str(
            r#"{"agent": "helper", "later": 1,
                "message": {"ts": "1", "started_at": "2026-01-01T00:00:00Z", "sent_chars": 2}}"#,
        )
        .unwrap();
        assert_eq!(record.agent, "helper");
        assert_eq!(record.rows, Rows::default());
        let message = record.message.unwrap();
        assert!(!message.stopped && !message.ended);
        assert_eq!(message.place, Place::default());
        assert_eq!(message.rows, []);
    }

    #[test]
    fn a_thread_record_of_another_version_can_be_read() {
        let record = r#"{"agent": "helper", "session_id": "s1", "later": 1}"#;
        let record: ThreadRecord = serde_json::from_str(record).unwrap();
        let expected = ThreadRecord {
            agent: "helper".into(),
            session_id: "s1".into(),
            ..Default::default()
        };
        assert_eq!(record, expected);
    }
}
