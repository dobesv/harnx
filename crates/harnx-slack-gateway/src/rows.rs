// SPDX-License-Identifier: MIT OR Apache-2.0

//! Working out which tool calls and sub-agents a Slack thread shows for a turn.

mod child;
mod group;
mod line;

use self::child::Child;
use self::group::Group;
pub(crate) use self::line::title_with;
use harnx_core::event::{SubAgentProgress, SubAgentProgressStatus};
use harnx_core::session::ToolOutput;
use harnx_core::tool::ToolCall;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// The rows of a turn that aren't over yet, or that Slack doesn't show yet.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rows {
    /// Oldest first. At most one group is open.
    entries: Vec<Entry>,
    /// How many groups there were since [`Self::leave_message`] last started over. Their row IDs
    /// come from it, because a provider may use a call ID again.
    groups: u64,
    /// The invocation IDs of the sub-agents that are over, so that a late report doesn't open a
    /// row again. One that failed keeps its details: it can still turn out otherwise.
    ended: BTreeMap<String, Option<String>>,
    /// The next call begins another turn. Until then late reports of this one may still come.
    turn_over: bool,
    /// See [`Self::pause`].
    paused: bool,
    /// Whether the calls wait for a person, according to the log. Unlike a pause, this doesn't
    /// depend on what Slack has, or on somebody having seen the session idle.
    pub waits: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Entry {
    Group(Group),
    Child(Child),
}

/// What Slack shows for a group of tool calls or for a sub-agent.
#[derive(Clone, Debug, PartialEq)]
pub struct WantedRow {
    /// `tool:<number of the group>` or `agent:<invocation ID>`.
    pub id: String,
    pub title: String,
    pub status: RowStatus,
    /// Only ever grows.
    pub details: String,
    pub link: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RowStatus {
    Running,
    Done,
    Failed,
}

impl Rows {
    /// The agent calls tools. From a `ToolCalls` entry.
    pub fn call(&mut self, calls: &[ToolCall]) {
        if calls.is_empty() {
            return;
        }
        self.paused = false;
        self.waits = false;
        self.turn_over = false;
        let open = self.groups_mut().find(|group| group.is_open());
        match open {
            Some(open) => open.add(calls),
            None => {
                self.groups += 1;
                let mut group = Group::new(self.groups);
                group.add(calls);
                self.entries.push(Entry::Group(group));
            }
        }
    }

    /// A call began. Lists it by its rendered summary. Only for a call that `call` added.
    pub fn started(&mut self, call_id: &str, summary: Option<&str>) {
        let is_listed = self.groups_mut().any(|group| group.start(call_id, summary));
        self.paused &= !is_listed;
    }

    /// Calls ended. From a `ToolResults` entry. Results of unknown calls are ignored.
    /// `link` gives the address of a session of an agent.
    pub fn settle(&mut self, results: &[ToolOutput], link: &dyn Fn(&str, &str) -> Option<String>) {
        for result in results {
            // Compaction writes old results to the log again, so only a call that ran counts.
            if !self.groups_mut().any(|group| group.settle(result)) {
                continue;
            }
            self.paused = false;
            self.waits = false;
            let report = result.output.get("sub_agent_progress");
            if let Some(progress) = report.and_then(|it| SubAgentProgress::deserialize(it).ok()) {
                let link = link(&progress.agent, &progress.session_id);
                self.child(&progress, link);
            }
        }
    }

    /// A sub-agent of this session reported progress. A new one closes the open group.
    pub fn child(&mut self, progress: &SubAgentProgress, link: Option<String>) {
        let before = self.paused.then(|| self.entries.clone());
        self.take_report(progress, link);
        // The same report may come again and again.
        self.paused = before.is_some_and(|before| before == self.entries);
    }

    fn take_report(&mut self, progress: &SubAgentProgress, link: Option<String>) {
        use SubAgentProgressStatus::{Cancelled, Done, Failed};

        let id = &progress.invocation_id;
        let failed_before = match self.ended.get(id) {
            // One that works in the background gets no row after the turn.
            None if self.turn_over => return,
            None => None,
            Some(Some(details)) if matches!(progress.status, Done | Cancelled) => {
                Some(details.clone())
            }
            Some(_) => return,
        };
        let found = self.entries.iter_mut().find_map(|entry| match entry {
            Entry::Child(child) if child.invocation_id == *id => Some(child),
            _ => None,
        });
        let ended = match found {
            Some(child) => child.report(progress, link, failed_before),
            None => {
                // A forgotten one that gets corrected isn't new.
                if failed_before.is_none() {
                    self.close_group();
                }
                let mut child = Child::new(progress);
                let ended = child.report(progress, link, failed_before);
                self.entries.push(Entry::Child(child));
                ended
            }
        };
        if let Some(details) = ended {
            let correctable = (progress.status == Failed).then_some(details);
            self.ended.insert(id.clone(), correctable);
        }
    }

    /// The agent goes on with text, so later calls get a new row.
    pub fn close_group(&mut self) {
        self.groups_mut().for_each(Group::close);
    }

    /// The turn is over. What is still running gets its last state.
    pub fn end_turn(&mut self) {
        for entry in &mut self.entries {
            match entry {
                Entry::Group(group) => group.stop(),
                Entry::Child(child) => {
                    if child.leave() {
                        self.ended.insert(child.invocation_id.clone(), None);
                    }
                }
            }
        }
        self.turn_over = true;
        self.paused = false;
        self.waits = false;
    }

    pub fn is_turn_over(&self) -> bool {
        self.turn_over
    }

    /// The session is idle within a turn, because it waits for a person. Slack shows that, so
    /// [`Self::all`] leaves out what is running until something happens to it.
    pub fn pause(&mut self) {
        self.paused = self.entries.iter().any(Entry::is_running);
    }

    /// The rows that Slack should show, oldest first, with their details already escaped and all
    /// text within its limits.
    pub fn all(&self) -> Vec<WantedRow> {
        let entries = self.entries.iter();
        let shown = entries.filter(|entry| !self.paused || !entry.is_running());
        shown.map(Entry::row).collect()
    }

    /// Forget the rows that are over and for which `is_shown` holds.
    pub fn forget(&mut self, is_shown: impl Fn(&WantedRow) -> bool) {
        self.entries
            .retain(|entry| entry.is_running() || !is_shown(&entry.row()));
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// No open message shows any of the rows. After the turn, start over then, except for what rows
    /// that are still to be sent depend on. Not before: the message of one turn may get the rows of
    /// the next too, and there each row needs its own ID and all the details it had.
    pub fn leave_message(&mut self) {
        if !self.turn_over {
            return;
        }
        let held: BTreeSet<&str> = self
            .entries
            .iter()
            .filter_map(|entry| match entry {
                Entry::Child(child) => Some(child.invocation_id.as_str()),
                Entry::Group(_) => None,
            })
            .collect();
        self.ended.retain(|id, _| held.contains(id.as_str()));
        // Their IDs stay their own.
        if self.entries.is_empty() {
            self.groups = 0;
        }
    }

    fn groups_mut(&mut self) -> impl Iterator<Item = &mut Group> {
        self.entries.iter_mut().filter_map(|entry| match entry {
            Entry::Group(group) => Some(group),
            Entry::Child(_) => None,
        })
    }
}

impl Entry {
    fn row(&self) -> WantedRow {
        match self {
            Entry::Group(group) => group.row(),
            Entry::Child(child) => child.row(),
        }
    }

    fn is_running(&self) -> bool {
        self.row().status == RowStatus::Running
    }
}

#[cfg(test)]
mod tests;
