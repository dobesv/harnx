// SPDX-License-Identifier: MIT OR Apache-2.0

//! Compare a snapshot with a watch's cursors: what is new, and the cursors to store
//! once it has been delivered. Pure; no I/O.

mod cursors;
mod decide;
mod fingerprint;
mod marker;

pub(crate) use marker::has_marker;

pub use cursors::{CursorError, Cursors, CURSOR_VERSION};

use decide::{
    check_decision, comment_event, own_or, review_comment_event, review_decision, status_decision,
};

use super::{
    event::Event,
    github::{
        Actor, CheckRun, CommitStatus, GithubApp, IssueComment, Review, ReviewComment, Snapshot,
    },
};
use std::collections::BTreeSet;

/// Check-run conclusions reported as failures.
const FAILED_CONCLUSIONS: [&str; 5] = [
    "failure",
    "timed_out",
    "cancelled",
    "action_required",
    "startup_failure",
];
/// Commit status states reported as failures.
const FAILED_STATES: [&str; 2] = ["error", "failure"];
const PENDING_REVIEW: &str = "PENDING";
const COMPLETED: &str = "completed";
const UNKNOWN_AUTHOR: &str = "ghost";

/// Whose comments are the watcher's own: comments posted with the server's own GitHub
/// identity whose attribution marker names either id are marked seen without being
/// delivered. The marker is plain text anyone can copy, so it only counts together with
/// `author`; with no known identity every comment is reported.
#[derive(Clone, Copy, Debug)]
pub struct WatchingSession<'a> {
    pub session_id: &'a str,
    pub storage_key: &'a str,
    pub author: Option<&'a SelfAuthor>,
}

/// The GitHub identity the server's credentials post as, which the agents' own GitHub
/// tools share.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SelfAuthor {
    /// A token's login (`GET /user`), compared case-insensitively.
    Login(String),
    /// A GitHub App's id, matched against `performed_via_github_app`.
    App(u64),
}

impl SelfAuthor {
    /// Whether an item with this author and App was posted by this identity.
    pub fn wrote(&self, user: Option<&Actor>, app: Option<&GithubApp>) -> bool {
        match self {
            Self::Login(login) => user.is_some_and(|u| u.login.eq_ignore_ascii_case(login)),
            Self::App(id) => app.is_some_and(|a| a.id == *id),
        }
    }
}

/// The result of comparing a snapshot with cursors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diff {
    /// New events, the terminal one last.
    pub events: Vec<Event>,
    /// Cursors to store once `events` are delivered.
    pub cursors: Cursors,
    /// The snapshot fingerprint differs from the stored one (activity).
    pub changed: bool,
    /// The pull request was merged or closed; this batch ends the watch.
    pub terminal: bool,
    /// Some lists of a closed pull request couldn't be read.
    pub incomplete: bool,
}

/// Registration was refused: the pull request is already closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the pull request is already {}", if *.merged { "merged" } else { "closed" })]
pub struct PrClosed {
    pub merged: bool,
}

/// The registration baseline: cursors with everything existing marked seen, and the
/// failures and conflict that are current now (returned in the tool result).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Baseline {
    pub cursors: Cursors,
    pub current: Vec<Event>,
}

enum Decision {
    Report(Event),
    Seen,
    Hold,
}

/// New events in `snapshot` since `before`.
pub fn diff(snapshot: &Snapshot, before: &Cursors, session: WatchingSession<'_>) -> Diff {
    let (events, ids) = track_lists(snapshot, before, session);
    let state = pr_state(&snapshot.pull, before);
    let fingerprint = fingerprint::of(snapshot, state.last_mergeable);
    assemble(
        events,
        ids,
        state,
        fingerprint,
        (before, snapshot.is_complete()),
    )
}

/// Id sets after a diff, in `Cursors` field order.
struct Ids([BTreeSet<u64>; 5]);

/// Pull-request level results of a diff.
struct PrState {
    conflict: Option<Event>,
    closed: Option<Event>,
    conflict_reported: bool,
    terminal: bool,
    last_mergeable: Option<bool>,
}

fn track_lists(
    snapshot: &Snapshot,
    before: &Cursors,
    session: WatchingSession<'_>,
) -> (Vec<Vec<Event>>, Ids) {
    let sha = snapshot.pull.head.sha.as_str();
    let (comments, seen_comments) = track(
        snapshot.issue_comments.as_deref(),
        &before.seen_comments,
        |c: &IssueComment| c.id,
        |c| {
            own_or(
                c.body.as_deref(),
                c.user.as_ref(),
                c.performed_via_github_app.as_ref(),
                session,
                || comment_event(c),
            )
        },
    );
    let (review_comments, seen_review_comments) = track(
        snapshot.review_comments.as_deref(),
        &before.seen_review_comments,
        |c: &ReviewComment| c.id,
        |c| {
            own_or(
                c.body.as_deref(),
                c.user.as_ref(),
                c.performed_via_github_app.as_ref(),
                session,
                || review_comment_event(c),
            )
        },
    );
    let (reviews, seen_reviews) = track(
        snapshot.reviews.as_deref(),
        &before.seen_reviews,
        |r: &Review| r.id,
        |r| review_decision(r, session),
    );
    let (checks, check_runs) = track(
        snapshot.check_runs.as_deref(),
        &before.reported_check_runs,
        |c: &CheckRun| c.id,
        |c| check_decision(c, sha),
    );
    let (statuses, reported_statuses) = track(
        snapshot.statuses.as_deref(),
        &before.reported_statuses,
        |s: &CommitStatus| s.id,
        |s| status_decision(s, sha),
    );
    (
        vec![comments, review_comments, reviews, checks, statuses],
        Ids([
            seen_comments,
            seen_review_comments,
            seen_reviews,
            check_runs,
            reported_statuses,
        ]),
    )
}

fn pr_state(pull: &super::github::PullRequest, before: &Cursors) -> PrState {
    let closed = pull.is_closed() && !before.terminal;
    PrState {
        conflict: (pull.mergeable == Some(false) && !before.conflict_reported)
            .then_some(Event::Conflict),
        closed: closed.then(|| Event::Closed {
            merged: pull.is_merged(),
        }),
        conflict_reported: pull.mergeable.map_or(before.conflict_reported, |m| !m),
        terminal: before.terminal || pull.is_closed(),
        last_mergeable: pull.mergeable.or(before.last_mergeable),
    }
}

fn assemble(
    lists: Vec<Vec<Event>>,
    Ids(
        [seen_comments, seen_review_comments, seen_reviews, reported_check_runs, reported_statuses],
    ): Ids,
    state: PrState,
    fingerprint: String,
    (before, complete): (&Cursors, bool),
) -> Diff {
    let terminal = state.closed.is_some();
    let events = lists
        .into_iter()
        .flatten()
        .chain(state.conflict)
        .chain(state.closed)
        .collect();
    Diff {
        changed: before.fingerprint.as_deref() != Some(fingerprint.as_str()),
        terminal,
        incomplete: !complete,
        events,
        cursors: Cursors {
            version: CURSOR_VERSION,
            seen_comments,
            seen_review_comments,
            seen_reviews,
            reported_check_runs,
            reported_statuses,
            conflict_reported: state.conflict_reported,
            terminal: state.terminal,
            last_mergeable: state.last_mergeable,
            fingerprint: Some(fingerprint),
        },
    }
}

/// The registration baseline for `snapshot`, or `PrClosed` when it can't be watched.
pub fn baseline(snapshot: &Snapshot, session: WatchingSession<'_>) -> Result<Baseline, PrClosed> {
    let closed = PrClosed {
        merged: snapshot.pull.is_merged(),
    };
    (!snapshot.pull.is_closed())
        .then(|| diff(snapshot, &Cursors::default(), session))
        .map(|diff| Baseline {
            current: diff.events.into_iter().filter(is_current_state).collect(),
            cursors: diff.cursors,
        })
        .ok_or(closed)
}

fn is_current_state(event: &Event) -> bool {
    matches!(
        event,
        Event::CheckFailed { .. } | Event::StatusFailed { .. } | Event::Conflict
    )
}

/// Decide each item not yet in `known`. Returns the events and the new id set: ids of
/// items still listed that are known or were decided (held items stay out). A list
/// that couldn't be read keeps the old set.
fn track<T>(
    items: Option<&[T]>,
    known: &BTreeSet<u64>,
    id: impl Fn(&T) -> u64,
    decide: impl Fn(&T) -> Decision,
) -> (Vec<Event>, BTreeSet<u64>) {
    let Some(items) = items else {
        return (Vec::new(), known.clone());
    };
    let mut events = Vec::new();
    let mut ids = BTreeSet::new();
    for item in items {
        let item_id = id(item);
        if known.contains(&item_id) {
            ids.insert(item_id);
            continue;
        }
        match decide(item) {
            Decision::Report(event) => {
                events.push(event);
                ids.insert(item_id);
            }
            Decision::Seen => {
                ids.insert(item_id);
            }
            Decision::Hold => {}
        }
    }
    (events, ids)
}

#[cfg(test)]
mod tests;
