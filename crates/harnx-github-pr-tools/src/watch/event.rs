// SPDX-License-Identifier: MIT OR Apache-2.0

//! What a poll reports to the watching session.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Event {
    Comment {
        id: u64,
        author: String,
        body: String,
        url: String,
    },
    ReviewComment {
        id: u64,
        author: String,
        path: Option<String>,
        line: Option<u64>,
        body: String,
        url: String,
    },
    Review {
        id: u64,
        author: String,
        /// GitHub's review state, e.g. `CHANGES_REQUESTED`.
        state: String,
        body: String,
        url: String,
    },
    CheckFailed {
        id: u64,
        name: String,
        conclusion: String,
        sha: String,
        url: Option<String>,
    },
    StatusFailed {
        id: u64,
        context: String,
        state: String,
        sha: String,
        description: Option<String>,
        url: Option<String>,
    },
    /// The pull request has merge conflicts with its base.
    Conflict,
    /// The pull request was merged or closed; the watch ends.
    Closed { merged: bool },
}

impl Event {
    /// Whether this event ends the watch.
    pub fn is_terminal(&self) -> bool {
        matches!(self, Event::Closed { .. })
    }
}
