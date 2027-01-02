// SPDX-License-Identifier: MIT OR Apache-2.0

//! Comparing the rows that a turn has with those that Slack shows.

use crate::{
    records::{OpenMessage, ShownRow},
    rows::{title_with, RowStatus, Rows, WantedRow},
    slack::RowUpdate,
};
use std::collections::{BTreeMap, BTreeSet};

/// Slack drops the rows of a message after these.
const MAX_ROWS: usize = 50;

/// How many rows that are over wait for Slack. With all their details they have to fit into a
/// record.
const MAX_WAITING: usize = 50;

const CONTINUED: &str = " (continued below)";
const WAITING: &str = " (waiting)";

pub fn is_shown(row: &WantedRow, shown: &[ShownRow]) -> bool {
    find(shown, &row.id).is_some_and(|known| {
        known.title == row.title
            && known.status == row.status
            && known.details >= row.details.len()
            && (known.has_link || row.link.is_none())
    })
}

/// What a message that shows `shown` lacks, as far as it has room.
pub fn changes(rows: &Rows, shown: &[ShownRow]) -> Vec<RowUpdate> {
    let mut room = MAX_ROWS.saturating_sub(own(shown).count());
    let mut changes = Vec::new();
    for row in rows.all().iter().filter(|row| !is_shown(row, shown)) {
        let known = own(shown).find(|known| known.id == row.id);
        if known.is_none() {
            let Some(left) = room.checked_sub(1) else {
                continue;
            };
            room = left;
        }
        changes.push(update(row, known));
    }
    changes
}

/// What a message that is about to be finished lacks of the rows it has. The running ones are
/// always among them, for [`continued`] and [`waiting`].
pub fn last_changes(rows: &Rows, shown: &[ShownRow]) -> Vec<RowUpdate> {
    let all = rows.all();
    let of_message = all.iter().filter_map(|row| {
        let known = own(shown).find(|known| known.id == row.id)?;
        let is_due = row.status == RowStatus::Running || !is_shown(row, shown);
        is_due.then(|| update(row, Some(known)))
    });
    of_message.collect()
}

/// How a finished message shows a row that goes on in the next one.
pub fn continued(update: RowUpdate) -> RowUpdate {
    not_running(update, CONTINUED)
}

/// How the last message shows a row that waits for a person.
pub fn waiting(update: RowUpdate) -> RowUpdate {
    not_running(update, WAITING)
}

/// No row may be running in a finished message.
fn not_running(update: RowUpdate, suffix: &str) -> RowUpdate {
    if update.status != RowStatus::Running {
        return update;
    }
    RowUpdate {
        title: title_with(&update.title, suffix),
        status: RowStatus::Done,
        ..update
    }
}

/// Slack has taken these changes, so it shows the changed rows as they are in `rows`.
pub fn accept(shown: &mut Vec<ShownRow>, updates: &[RowUpdate], rows: &Rows) {
    let is_updated = |row: &WantedRow| updates.iter().any(|update| update.id == row.id);
    for row in rows.all().into_iter().filter(is_updated) {
        let had_link = own(shown).any(|known| known.id == row.id && known.has_link);
        shown.retain(|known| known.id != row.id);
        shown.push(ShownRow {
            id: row.id,
            title: row.title,
            status: row.status,
            details: row.details.len(),
            has_link: had_link || row.link.is_some(),
            earlier: false,
        });
    }
}

/// Whether the message has any rows.
pub fn has_rows(shown: &[ShownRow]) -> bool {
    own(shown).next().is_some()
}

/// The message's rows by their IDs, once it has these changes.
pub fn after<'a>(shown: &'a [ShownRow], changes: &'a [RowUpdate]) -> BTreeMap<&'a str, RowStatus> {
    let shown = own(shown).map(|row| (row.id.as_str(), row.status));
    let changed = changes.iter().map(|row| (row.id.as_str(), row.status));
    shown.chain(changed).collect()
}

/// Whether Slack would fail a row if the message timed out.
pub fn has_running(shown: &[ShownRow]) -> bool {
    own(shown).any(|row| row.status == RowStatus::Running)
}

/// The message takes no more. Of its rows only the running ones matter to later messages.
pub fn end(message: &mut OpenMessage) {
    message.ended = true;
    message.rows.retain(|row| row.status == RowStatus::Running);
    message.rows.iter_mut().for_each(|row| row.earlier = true);
}

/// Forget the oldest of the rows that are over and wait for Slack, if there are too many. Not those
/// that the open message has, which are never too many: it would end with a row that runs.
pub fn limit_waiting(rows: &mut Rows, shown: &[ShownRow]) {
    let all = rows.all();
    let is_waiting = |row: &&WantedRow| row.status != RowStatus::Running && !is_shown(row, shown);
    let count = all.iter().filter(is_waiting).count();
    let surplus = count.saturating_sub(MAX_WAITING);
    let is_new = |row: &&WantedRow| !own(shown).any(|known| known.id == row.id);
    let new = all.iter().filter(is_waiting).filter(is_new);
    let oldest: BTreeSet<&str> = new.take(surplus).map(|row| row.id.as_str()).collect();
    rows.forget(|row| oldest.contains(row.id.as_str()));
}

fn find<'a>(shown: &'a [ShownRow], id: &str) -> Option<&'a ShownRow> {
    shown.iter().find(|row| row.id == id)
}

/// Without those that only earlier messages have.
fn own(shown: &[ShownRow]) -> impl Iterator<Item = &ShownRow> {
    shown.iter().filter(|row| !row.earlier)
}

/// What to send of the row when the message has `known` of it.
fn update(row: &WantedRow, known: Option<&ShownRow>) -> RowUpdate {
    let (sent, has_link) = known.map_or((0, false), |known| (known.details, known.has_link));
    // Another version may have counted differently. Details that come twice are better than none.
    let news = row.details.get(sent..).unwrap_or(&row.details);
    RowUpdate {
        id: row.id.clone(),
        title: row.title.clone(),
        status: row.status,
        details: (!news.is_empty()).then(|| news.to_owned()),
        link: row.link.clone().filter(|_| !has_link),
    }
}

#[cfg(test)]
mod tests;
