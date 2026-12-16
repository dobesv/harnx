// SPDX-License-Identifier: MIT OR Apache-2.0

//! Per-item decisions: report, mark seen or hold back.

use super::{
    marker, Decision, WatchingSession, COMPLETED, FAILED_CONCLUSIONS, FAILED_STATES,
    PENDING_REVIEW, UNKNOWN_AUTHOR,
};
use crate::watch::{
    event::Event,
    github::{Actor, CheckRun, CommitStatus, GithubApp, IssueComment, Review, ReviewComment},
};

/// `Seen` for the session's own comment: posted with the server's identity and carrying
/// an attribution marker naming the session. Everything else is reported, including
/// everything when the identity isn't known.
pub(super) fn own_or(
    body: Option<&str>,
    user: Option<&Actor>,
    app: Option<&GithubApp>,
    session: WatchingSession<'_>,
    event: impl FnOnce() -> Event,
) -> Decision {
    let ours = session.author.is_some_and(|author| author.wrote(user, app));
    body.filter(|_| ours)
        .and_then(marker::session_id)
        .filter(|id| id == session.session_id || id == session.storage_key)
        .map_or_else(|| Decision::Report(event()), |_| Decision::Seen)
}

pub(super) fn review_decision(review: &Review, session: WatchingSession<'_>) -> Decision {
    Some(review)
        .filter(|review| review.state != PENDING_REVIEW)
        .map_or(Decision::Hold, |review| {
            own_or(
                review.body.as_deref(),
                review.user.as_ref(),
                review.performed_via_github_app.as_ref(),
                session,
                || review_event(review),
            )
        })
}

pub(super) fn review_event(review: &Review) -> Event {
    Event::Review {
        id: review.id,
        author: author(review.user.as_ref()),
        state: review.state.clone(),
        body: review.body.clone().unwrap_or_default(),
        url: review.html_url.clone(),
    }
}

pub(super) fn check_decision(run: &CheckRun, sha: &str) -> Decision {
    let failed = run.status == COMPLETED
        && run
            .conclusion
            .as_deref()
            .is_some_and(|c| FAILED_CONCLUSIONS.contains(&c));
    if !failed {
        return Decision::Hold;
    }
    Decision::Report(Event::CheckFailed {
        id: run.id,
        name: run.name.clone(),
        conclusion: run.conclusion.clone().unwrap_or_default(),
        sha: sha.to_owned(),
        url: run.html_url.clone().or_else(|| run.details_url.clone()),
    })
}

pub(super) fn status_decision(status: &CommitStatus, sha: &str) -> Decision {
    if !FAILED_STATES.contains(&status.state.as_str()) {
        return Decision::Hold;
    }
    Decision::Report(Event::StatusFailed {
        id: status.id,
        context: status.context.clone(),
        state: status.state.clone(),
        sha: sha.to_owned(),
        description: status.description.clone(),
        url: status.target_url.clone(),
    })
}

pub(super) fn comment_event(comment: &IssueComment) -> Event {
    Event::Comment {
        id: comment.id,
        author: author(comment.user.as_ref()),
        body: comment.body.clone().unwrap_or_default(),
        url: comment.html_url.clone(),
    }
}

pub(super) fn review_comment_event(comment: &ReviewComment) -> Event {
    Event::ReviewComment {
        id: comment.id,
        author: author(comment.user.as_ref()),
        path: comment.path.clone(),
        line: comment.line,
        body: comment.body.clone().unwrap_or_default(),
        url: comment.html_url.clone(),
    }
}

pub(super) fn author(user: Option<&Actor>) -> String {
    user.map_or_else(|| UNKNOWN_AUTHOR.to_owned(), |u| u.login.clone())
}
