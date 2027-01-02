// SPDX-License-Identifier: MIT OR Apache-2.0

//! Talking to Slack.

mod chunk;
pub mod client;
mod failure;
pub mod socket;

pub use chunk::{Chunk, RowUpdate};
pub use client::Slack;
pub use failure::SlackFailure;

use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};

/// A thread in a Slack channel or DM.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ThreadRef {
    pub channel: String,
    /// The `ts` of the thread's first message.
    pub ts: String,
}

impl ThreadRef {
    /// The thread as the last two tokens of a NATS subject or key.
    pub fn subject_tokens(&self) -> Result<String> {
        let is_ts = self
            .ts
            .split_once('.')
            .is_some_and(|(seconds, count)| is_number(seconds) && is_number(count));
        let mut channel = self.channel.bytes();
        let is_channel =
            !self.channel.is_empty() && channel.all(|byte| byte.is_ascii_alphanumeric());
        // Anything else could name other threads or none.
        ensure!(is_ts && is_channel, "not a Slack thread: {self:?}");
        Ok(format!("{}.{}", self.channel, ts_token(&self.ts)))
    }
}

fn is_number(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

/// A message's `ts` without the `.`, which separates tokens in NATS.
pub fn ts_token(ts: &str) -> String {
    ts.replace('.', "-")
}
