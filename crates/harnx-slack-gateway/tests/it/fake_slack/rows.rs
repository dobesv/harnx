// SPDX-License-Identifier: MIT OR Apache-2.0

//! The rows of a streamed message, which Slack calls tasks.

use serde_json::Value;

/// Slack drops the rows after these.
const MAX_ROWS: usize = 50;

/// A row as Slack shows it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FakeRow {
    pub id: String,
    pub title: String,
    pub status: String,
    pub details: String,
    pub links: Vec<String>,
}

/// Whether the call changes any rows.
pub fn has_rows(call: &Value) -> bool {
    let mut chunks = call["chunks"].as_array().into_iter().flatten();
    chunks.any(|chunk| chunk["type"] == "task_update")
}

#[derive(Default)]
pub struct Plan {
    title: Option<String>,
    pub rows: Vec<FakeRow>,
}

impl Plan {
    /// Whether Slack takes these chunks. It refuses a call as a whole.
    pub fn check(chunks: &Value) -> Result<(), &'static str> {
        let is_valid = |chunk: &Value| match chunk["type"].as_str() {
            Some("task_update") => FakeRow::read(chunk).is_some(),
            Some("plan_update") => chunk["title"].is_string(),
            _ => true,
        };
        let mut chunks = chunks.as_array().into_iter().flatten();
        chunks.all(is_valid).then_some(()).ok_or("invalid_chunks")
    }

    pub fn update(&mut self, chunks: &Value) {
        for chunk in chunks.as_array().into_iter().flatten() {
            if let Some(update) = FakeRow::read(chunk) {
                self.update_row(update);
            } else if chunk["type"] == "plan_update" {
                self.title = chunk["title"].as_str().map(str::to_owned);
            }
        }
    }

    fn update_row(&mut self, update: FakeRow) {
        let has_room = self.rows.len() < MAX_ROWS;
        match self.rows.iter_mut().find(|row| row.id == update.id) {
            Some(row) => {
                row.title = update.title;
                row.status = update.status;
                row.details.push_str(&update.details);
                row.links.extend(update.links);
            }
            None if has_room => self.rows.push(update),
            None => {}
        }
    }

    /// What stands above the rows. Slack writes something itself if no call says what.
    pub fn heading(&self) -> Option<String> {
        let has = |status: &str| self.rows.iter().rfind(|row| row.status == status);
        let own = || match (has("in_progress"), has("error")) {
            (Some(row), _) => row.title.as_str(),
            (None, Some(_)) => "Something went wrong",
            (None, None) => "Thinking completed",
        };
        let title = self.title.clone();
        title.or_else(|| (!self.rows.is_empty()).then(|| own().to_owned()))
    }

    /// Slack fails what still runs when the message is finished or its stream times out.
    pub fn finish(&mut self) {
        let running = |row: &&mut FakeRow| row.status == "in_progress";
        for row in self.rows.iter_mut().filter(running) {
            row.status = "error".to_owned();
        }
    }
}

impl FakeRow {
    /// `None` for a chunk that isn't a valid row.
    fn read(chunk: &Value) -> Option<Self> {
        let text = |name: &str| chunk[name].as_str().map(str::to_owned);
        let sources = chunk["sources"].as_array().into_iter().flatten();
        let links: Option<_> = sources
            .map(|source| source["text"].as_str().and(source["url"].as_str()))
            .map(|url| url.map(str::to_owned))
            .collect();
        let status = text("status")?;
        let is_known = ["pending", "in_progress", "complete", "error"].contains(&status.as_str());
        (chunk["type"] == "task_update" && is_known).then_some(Self {
            id: text("id")?,
            title: text("title")?,
            status,
            details: text("details").unwrap_or_default(),
            links: links?,
        })
    }
}
