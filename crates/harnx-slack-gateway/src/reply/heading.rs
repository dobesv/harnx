// SPDX-License-Identifier: MIT OR Apache-2.0

//! What stands above the rows of a message. Slack would write its own heading, and "Something went
//! wrong" once a row has failed.

use super::cards;
use crate::{
    records::ShownRow,
    rows::{RowStatus, Rows},
    slack::RowUpdate,
};

const WORKING: &str = "Working\u{2026}";
const WAITING: &str = "Waiting\u{2026}";

/// What becomes of the message with the call that has the heading.
#[derive(Clone, Copy, PartialEq)]
pub enum Fate {
    GoesOn,
    /// The reply goes on in another message, or its session is gone.
    IsLeft,
    /// The reply is over, or waits for a person.
    Ends,
}

/// The heading of a message that shows `shown`, once it has the `changes` too.
pub fn heading(
    fate: Fate,
    rows: &Rows,
    shown: &[ShownRow],
    changes: &[RowUpdate],
) -> Option<String> {
    let goes_on_below = fate == Fate::IsLeft && !rows.is_turn_over();
    if goes_on_below && cards::has_rows(shown) {
        return Some(WORKING.to_owned());
    }
    if changes.is_empty() {
        return None;
    }
    let after = cards::after(shown, changes);
    let is_running = |id: &str| after.get(id) == Some(&RowStatus::Running);
    let all = rows.all();
    Some(match all.into_iter().rfind(|row| is_running(&row.id)) {
        Some(_) if fate == Fate::Ends => WAITING.to_owned(),
        Some(newest) => newest.title,
        None => count(after.values()),
    })
}

fn count<'a>(rows: impl ExactSizeIterator<Item = &'a RowStatus>) -> String {
    let steps = match rows.len() {
        1 => "1 step".to_owned(),
        count => format!("{count} steps"),
    };
    match rows.filter(|status| **status == RowStatus::Failed).count() {
        0 => steps,
        failed => format!("{steps}, {failed} failed"),
    }
}
