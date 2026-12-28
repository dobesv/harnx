// SPDX-License-Identifier: MIT OR Apache-2.0

//! The plan text version: one value for everything in a plan that a reviewer reads, so an
//! approval can later be compared with the plan as it is now.
//!
//! It is a SHA-256 over the items in URL order. A NATS record that parses contributes its title,
//! summary, dependencies and body. Its status, tags, author, assignee, executor, branch, issue
//! links (`github_owner_repo`, `github_issue`, `external_task_url`) and timestamps are
//! bookkeeping and are left out, as is any front matter the parser doesn't know. A record that
//! doesn't parse, and every item of a file plan, contributes its whole content.
//!
//! Stored approvals keep the value, so changing what is hashed, or how, needs a new `v<N>-`
//! prefix.

use harnx_blob_store::plans;
use sha2::{Digest, Sha256};

use super::{ItemContent, PlanContent, PlanItemKind, PlanOrigin};

impl PlanContent {
    /// The version of this plan's reviewable text, starting with `v1-nats-` or `v1-file-`.
    /// The order of `items` doesn't matter.
    pub fn version(&self) -> String {
        format!("{}{}", prefix(self.origin), digest(self))
    }
}

fn prefix(origin: PlanOrigin) -> &'static str {
    match origin {
        PlanOrigin::Nats => "v1-nats-",
        PlanOrigin::File => "v1-file-",
    }
}

/// Hex SHA-256 of the items in URL order.
fn digest(content: &PlanContent) -> String {
    let mut items: Vec<_> = content.items.iter().collect();
    items.sort_by(|a, b| a.url.cmp(&b.url));
    let mut fields = Fields(Sha256::new());
    items
        .into_iter()
        .for_each(|item| fields.item(content.origin, item));
    fields
        .0
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The parts of a stored record that are plan text.
#[derive(Default)]
struct RecordText {
    title: Option<String>,
    summary: Option<String>,
    dependencies: Vec<String>,
    body: String,
}

/// `None` when the record doesn't parse.
fn record_text(item: &ItemContent) -> Option<RecordText> {
    let content = &item.content;
    Some(match item.kind {
        PlanItemKind::Index => {
            let plan = plans::parse_plan(content).ok()?;
            RecordText {
                title: plan.front.title,
                summary: plan.front.summary,
                body: plan.body,
                ..RecordText::default()
            }
        }
        PlanItemKind::Task => {
            let task = plans::parse_task(content).ok()?;
            RecordText {
                title: Some(task.front.title),
                summary: task.front.summary,
                dependencies: task.front.dependencies,
                body: task.body,
            }
        }
        PlanItemKind::Note => {
            let note = plans::parse_note(content).ok()?;
            RecordText {
                summary: note.front.summary,
                body: note.body,
                ..RecordText::default()
            }
        }
    })
}

/// Hash input. Every string is length-prefixed, every list is count-prefixed, and a tag says
/// which fields follow, so different plans can't produce the same bytes.
struct Fields(Sha256);

impl Fields {
    fn item(&mut self, origin: PlanOrigin, item: &ItemContent) {
        self.text(&item.url);
        let parsed = match origin {
            PlanOrigin::Nats => record_text(item),
            PlanOrigin::File => None,
        };
        let Some(record) = parsed else {
            self.text("raw");
            self.text(&item.content);
            return;
        };
        self.text("parsed");
        self.optional(record.title.as_deref());
        self.optional(record.summary.as_deref());
        self.count(record.dependencies.len());
        for dependency in &record.dependencies {
            self.text(dependency);
        }
        self.text(&record.body);
    }

    fn count(&mut self, count: usize) {
        self.0.update((count as u64).to_be_bytes());
    }

    fn text(&mut self, value: &str) {
        self.count(value.len());
        self.0.update(value.as_bytes());
    }

    fn optional(&mut self, value: Option<&str>) {
        self.count(usize::from(value.is_some()));
        if let Some(value) = value {
            self.text(value);
        }
    }
}

#[cfg(test)]
mod tests;
