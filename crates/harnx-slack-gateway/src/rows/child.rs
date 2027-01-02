// SPDX-License-Identifier: MIT OR Apache-2.0

//! The row of a sub-agent.

use super::{line, RowStatus, WantedRow};
use harnx_core::event::{SubAgentProgress, SubAgentProgressStatus};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Child {
    pub invocation_id: String,
    agent: String,
    /// How it ended, if it did.
    status: Option<RowStatus>,
    /// The turn ended before the sub-agent did.
    left_running: bool,
    details: String,
    link: Option<String>,
}

impl Child {
    pub fn new(progress: &SubAgentProgress) -> Self {
        Self {
            invocation_id: progress.invocation_id.clone(),
            agent: line::one_line(&progress.agent),
            ..Self::default()
        }
    }

    /// Take in a report. If it has an outcome, returns the details, which begin with
    /// `failed_before`.
    pub fn report(
        &mut self,
        progress: &SubAgentProgress,
        link: Option<String>,
        failed_before: Option<String>,
    ) -> Option<String> {
        self.link = link.or(self.link.take());
        let (status, word) = match progress.status {
            SubAgentProgressStatus::Done => (RowStatus::Done, "done"),
            SubAgentProgressStatus::Failed => (RowStatus::Failed, "failed"),
            SubAgentProgressStatus::Cancelled => (RowStatus::Failed, "cancelled"),
            // It may still be at work.
            SubAgentProgressStatus::Running
            | SubAgentProgressStatus::Cancelling
            | SubAgentProgressStatus::Unconfirmed => return None,
        };
        let outcome = line::of_outcome(word, progress);
        self.status = Some(status);
        self.details = match failed_before {
            Some(before) => format!("{before}\n{outcome}"),
            None => outcome,
        };
        Some(self.details.clone())
    }

    /// The turn is over. Returns whether the sub-agent is still running.
    pub fn leave(&mut self) -> bool {
        if self.status.is_some() {
            return false;
        }
        self.status = Some(RowStatus::Done);
        self.left_running = true;
        true
    }

    pub fn row(&self) -> WantedRow {
        let suffix = if self.left_running {
            " (still running)"
        } else {
            ""
        };
        WantedRow {
            id: format!("agent:{}", self.invocation_id),
            title: line::title_with(&self.agent, suffix),
            status: self.status.unwrap_or(RowStatus::Running),
            details: self.details.clone(),
            link: self.link.clone(),
        }
    }
}
