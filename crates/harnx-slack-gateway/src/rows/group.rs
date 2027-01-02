// SPDX-License-Identifier: MIT OR Apache-2.0

//! The row of the tool calls that an agent made without writing anything in between.

use super::line::{self, Details};
use super::{RowStatus, WantedRow};
use harnx_core::session::ToolOutput;
use harnx_core::tool::ToolCall;
use serde::{Deserialize, Serialize};

/// Settled calls are only counted, so that the saved record stays small.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Group {
    number: u64,
    /// How many calls each title has, in the order of first use.
    titles: Vec<(String, u64)>,
    running: Vec<Call>,
    failed: bool,
    closed: bool,
    /// The turn ended while calls were running.
    stopped: bool,
    details: Details,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Call {
    id: Option<String>,
    name: String,
    /// From the arguments, until a summary replaces it.
    line: Option<String>,
    listed: bool,
}

impl Group {
    pub fn new(number: u64) -> Self {
        Self {
            number,
            ..Self::default()
        }
    }

    /// Whether more calls may join.
    pub fn is_open(&self) -> bool {
        !self.closed
    }

    pub fn add(&mut self, calls: &[ToolCall]) {
        calls.iter().for_each(|call| self.add_one(call));
    }

    fn add_one(&mut self, call: &ToolCall) {
        let name = line::one_line(&call.name);
        let title = line::title_of(&name);
        match self.titles.iter_mut().find(|(known, _)| known == title) {
            Some((_, count)) => *count += 1,
            None => self.titles.push((title.to_owned(), 1)),
        }
        self.running.push(Call {
            id: call.id.clone(),
            line: line::of_arguments(&name, &call.arguments),
            name,
            listed: false,
        });
    }

    /// List a running call. Returns whether it is one of this group's.
    pub fn start(&mut self, call_id: &str, summary: Option<&str>) -> bool {
        let is_it = |call: &&mut Call| !call.listed && call.id.as_deref() == Some(call_id);
        let Some(call) = self.running.iter_mut().find(is_it) else {
            return false;
        };
        if let Some(summary) = summary.and_then(line::of_summary) {
            call.line = Some(summary);
        }
        call.listed = true;
        if let Some(line) = &call.line {
            self.details.push(line);
        }
        true
    }

    /// Take the result of a running call. Returns whether the call is one of this group's.
    pub fn settle(&mut self, result: &ToolOutput) -> bool {
        // Cut like the stored names.
        let name = line::one_line(&result.name);
        let is_it =
            |call: &Call| call.id == result.id && (result.id.is_some() || call.name == name);
        let Some(index) = self.running.iter().position(is_it) else {
            return false;
        };
        let call = self.running.remove(index);
        let failed = ["is_error", "isError", "blocked_by_hook"]
            .iter()
            .any(|flag| result.output[*flag] == true);
        self.failed |= failed;
        if let Some(line) = call.line.as_ref().filter(|_| !call.listed) {
            self.details.push(line);
        }
        if failed {
            let what = call.line.as_ref().unwrap_or(&call.name);
            self.details.push(&line::of_failure(what));
        }
        true
    }

    pub fn close(&mut self) {
        self.closed = true;
    }

    /// The turn is over, so no result is waited for.
    pub fn stop(&mut self) {
        self.close();
        self.stopped |= !self.running.is_empty();
        self.running.clear();
    }

    pub fn row(&self) -> WantedRow {
        let titles: Vec<String> = self
            .titles
            .iter()
            .map(|(title, count)| match count {
                1 => title.clone(),
                _ => format!("{title} \u{d7}{count}"),
            })
            .collect();
        let status = if !self.closed || !self.running.is_empty() {
            RowStatus::Running
        } else if self.failed || self.stopped {
            RowStatus::Failed
        } else {
            RowStatus::Done
        };
        let suffix = if self.stopped { " (stopped)" } else { "" };
        WantedRow {
            id: format!("tool:{}", self.number),
            title: line::title_with(&titles.join(", "), suffix),
            status,
            details: self.details.text().to_owned(),
            link: None,
        }
    }
}
