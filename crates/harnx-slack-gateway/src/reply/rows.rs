// SPDX-License-Identifier: MIT OR Apache-2.0

//! The rows of a reply, next to its text.

use super::{
    cards,
    heading::{heading, Fate},
    message, Reply,
};
use crate::{
    records::ShownRow,
    rows::Rows,
    slack::{Chunk, RowUpdate, SlackFailure},
};
use tokio::time::Instant;

impl Reply {
    /// Go on with these rows after a takeover. The next flush sends what Slack lacks of them.
    pub fn set_rows(&mut self, rows: Rows) {
        self.rows = rows;
        self.forget_rows();
    }

    /// Change the rows. The next flush sends the news.
    pub fn change_rows(&mut self, change: impl FnOnce(&mut Rows)) {
        change(&mut self.rows);
        self.forget_rows();
    }

    /// The rows that aren't over, or of which Slack lacks something.
    pub fn rows(&self) -> &Rows {
        &self.rows
    }

    /// Whether Slack lacks something of the rows that it should have.
    pub fn has_unsent_rows(&self) -> bool {
        let shown = self.shown_rows();
        let all = self.rows.all();
        !self.drops_rows() && all.iter().any(|row| !cards::is_shown(row, shown))
    }

    /// Whether the rest of the reply shows no rows. Then a row is dropped once it is over.
    fn drops_rows(&self) -> bool {
        self.rows_refused || self.is_plain || self.is_stopped()
    }

    /// Forget the rows that need no more calls.
    pub(super) fn forget_rows(&mut self) {
        let drops_all = self.drops_rows();
        let shown = self.shown_rows().to_vec();
        self.rows
            .forget(|row| drops_all || cards::is_shown(row, &shown));
        cards::limit_waiting(&mut self.rows, &shown);
    }

    /// The rows as Slack has them.
    pub(super) fn shown_rows(&self) -> &[ShownRow] {
        let open = self.open.as_ref();
        open.map_or(&self.earlier_rows, |open| &open.rows)
    }

    /// What of the rows goes into the open message, or into the next one if that has ended.
    pub(super) fn row_changes(&self) -> Vec<RowUpdate> {
        if self.drops_rows() || self.is_old() || self.rows_retry.is_waiting() {
            return Vec::new();
        }
        cards::changes(&self.rows, self.shown_rows())
    }

    /// What the open message still gets of its rows when it is finished. Nothing while they
    /// wait because Slack had a problem with them, or the text would wait for that again.
    pub(super) fn last_row_changes(&self) -> Vec<RowUpdate> {
        if self.drops_rows() || self.rows_retry.is_waiting() {
            return Vec::new();
        }
        cards::last_changes(&self.rows, self.shown_rows())
    }

    /// What a call with these changes writes above the rows. It waits with them, and is refused
    /// with them.
    pub(super) fn heading(&self, fate: Fate, changes: &[RowUpdate]) -> Option<String> {
        if self.drops_rows() || self.rows_retry.is_waiting() {
            return None;
        }
        heading(fate, &self.rows, self.shown_rows(), changes)
    }

    /// Whether the rows alone are a reason to call Slack.
    pub(super) fn rows_need_a_call(&self) -> bool {
        let may_send = !self.rows_retry.is_waiting() && self.has_unsent_rows();
        may_send || self.is_old() && self.finish_time().is_some()
    }

    /// When the open message has to be finished, before Slack ends it and fails its running rows.
    pub(super) fn finish_time(&self) -> Option<Instant> {
        let open = self.open.as_ref().filter(|open| !open.ended)?;
        let has_running = !self.drops_rows() && cards::has_running(&open.rows);
        let time_left = self.timings.message_age.saturating_sub(message::age(open));
        has_running.then(|| Instant::now() + time_left)
    }

    /// Whether nothing should be added to the open message any more.
    pub(super) fn is_old(&self) -> bool {
        let open = self.open.as_ref().filter(|open| !open.ended);
        open.is_some_and(|open| message::age(open) >= self.timings.message_age)
    }
}

/// Whether a call with these rows is worth waiting for. Slack limits the rate of text as well, but
/// it may have another problem only with the rows.
pub(super) fn is_worth_a_wait(rows: &[RowUpdate], failure: &SlackFailure) -> bool {
    rows.is_empty() || matches!(failure, SlackFailure::RateLimited { .. })
}

/// The chunks of a call. It may have only rows.
pub(super) fn chunks<'a>(
    rows: &[RowUpdate],
    heading: Option<&'a str>,
    text: &'a str,
) -> Vec<Chunk<'a>> {
    let rows = rows.iter().cloned().map(Chunk::Row);
    let heading = heading.map(Chunk::PlanTitle);
    let text = (!text.is_empty()).then_some(Chunk::Text(text));
    rows.chain(heading).chain(text).collect()
}
