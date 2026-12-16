// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use crate::watch::github::{Actor, GithubApp, Head, PullRequest};

/// The server posts as GitHub App 9.
const SESSION: WatchingSession<'static> = WatchingSession {
    session_id: "sess-1",
    storage_key: "key-1",
    author: Some(&SelfAuthor::App(9)),
};

fn ours() -> Option<GithubApp> {
    Some(GithubApp { id: 9 })
}

fn open_pr() -> Snapshot {
    Snapshot {
        pull: PullRequest {
            number: 7,
            html_url: "https://github.com/o/r/pull/7".into(),
            state: "open".into(),
            updated_at: "2026-01-01T00:00:00Z".into(),
            mergeable: Some(true),
            head: Head {
                sha: "abcdef123456".into(),
            },
            ..PullRequest::default()
        },
        check_runs: Some(vec![]),
        statuses: Some(vec![]),
        issue_comments: Some(vec![]),
        review_comments: Some(vec![]),
        reviews: Some(vec![]),
    }
}

fn user(login: &str) -> Option<Actor> {
    Some(Actor {
        login: login.into(),
    })
}

fn comment(id: u64, body: &str) -> IssueComment {
    IssueComment {
        id,
        html_url: format!("https://github.com/o/r/pull/7#issuecomment-{id}"),
        body: Some(body.into()),
        user: user("bob"),
        performed_via_github_app: ours(),
        updated_at: "2026-01-01T00:00:00Z".into(),
    }
}

fn review(id: u64, state: &str, body: &str) -> Review {
    Review {
        id,
        html_url: format!("https://github.com/o/r/pull/7#pullrequestreview-{id}"),
        body: Some(body.into()),
        user: user("carol"),
        performed_via_github_app: ours(),
        state: state.into(),
    }
}

fn run(id: u64, name: &str, status: &str, conclusion: Option<&str>) -> CheckRun {
    CheckRun {
        id,
        name: name.into(),
        status: status.into(),
        conclusion: conclusion.map(Into::into),
        html_url: Some(format!("https://github.com/o/r/runs/{id}")),
        details_url: None,
    }
}

fn status(id: u64, context: &str, state: &str) -> CommitStatus {
    CommitStatus {
        id,
        context: context.into(),
        state: state.into(),
        target_url: None,
        description: Some("build broke".into()),
    }
}

fn marker(session: &str) -> String {
    format!(
        "Done.\n\n<!-- coding-agent:v1 {{\"harness\":\"harnx\",\"session_id\":\"{session}\"}} -->"
    )
}

/// Diff `snapshot` against `cursors`, check a repeat diff is empty, return the first.
fn step(snapshot: &Snapshot, cursors: &Cursors) -> Diff {
    let first = diff(snapshot, cursors, SESSION);
    let again = diff(snapshot, &first.cursors, SESSION);
    assert!(again.events.is_empty(), "repeat diff: {:?}", again.events);
    assert!(!again.changed);
    first
}

#[test]
fn every_event_kind_is_detected_once() {
    let mut snapshot = open_pr();
    let base = step(&snapshot, &Cursors::default()).cursors;
    snapshot.issue_comments = Some(vec![comment(1, "hi")]);
    snapshot.review_comments = Some(vec![ReviewComment {
        id: 2,
        body: Some("nit".into()),
        user: user("alice"),
        path: Some("src/x.rs".into()),
        line: Some(42),
        ..ReviewComment::default()
    }]);
    snapshot.reviews = Some(vec![review(3, "CHANGES_REQUESTED", "fix it")]);
    snapshot.check_runs = Some(vec![run(4, "lint", "completed", Some("failure"))]);
    snapshot.statuses = Some(vec![status(5, "ci/build", "error")]);
    snapshot.pull.mergeable = Some(false);
    let result = step(&snapshot, &base);
    let kinds: Vec<&str> = result
        .events
        .iter()
        .map(|e| match e {
            Event::Comment { .. } => "comment",
            Event::ReviewComment { .. } => "review_comment",
            Event::Review { .. } => "review",
            Event::CheckFailed { .. } => "check",
            Event::StatusFailed { .. } => "status",
            Event::Conflict => "conflict",
            Event::Closed { .. } => "closed",
        })
        .collect();
    assert_eq!(
        kinds,
        [
            "comment",
            "review_comment",
            "review",
            "check",
            "status",
            "conflict"
        ]
    );
    assert!(result.changed);
    assert!(!result.terminal);
}

#[test]
fn pending_reviews_are_held_until_submitted() {
    let mut snapshot = open_pr();
    snapshot.reviews = Some(vec![review(9, "PENDING", "draft")]);
    let held = step(&snapshot, &Cursors::default());
    assert!(held.events.is_empty());
    assert!(!held.cursors.seen_reviews.contains(&9));
    snapshot.reviews = Some(vec![review(9, "COMMENTED", "draft")]);
    let submitted = step(&snapshot, &held.cursors);
    assert!(matches!(
        submitted.events[..],
        [Event::Review { id: 9, .. }]
    ));
}

#[test]
fn mergeable_flapping_gives_two_conflicts() {
    let mut snapshot = open_pr();
    let mut cursors = Cursors::default();
    let mut conflicts = 0;
    for mergeable in [Some(false), None, Some(true), Some(false)] {
        snapshot.pull.mergeable = mergeable;
        let result = step(&snapshot, &cursors);
        conflicts += result
            .events
            .iter()
            .filter(|e| matches!(e, Event::Conflict))
            .count();
        cursors = result.cursors;
    }
    assert_eq!(conflicts, 2);
}

#[test]
fn null_mergeable_is_not_a_change() {
    let mut snapshot = open_pr();
    let first = step(&snapshot, &Cursors::default());
    snapshot.pull.mergeable = None;
    let second = diff(&snapshot, &first.cursors, SESSION);
    assert!(!second.changed);
    assert_eq!(second.cursors.last_mergeable, Some(true));
}

#[test]
fn failing_check_runs_are_reported_per_id() {
    let mut snapshot = open_pr();
    let mut cursors = Cursors::default();
    snapshot.check_runs = Some(vec![
        run(10, "test", "in_progress", None),
        run(11, "lint", "completed", Some("success")),
    ]);
    cursors = step(&snapshot, &cursors).cursors;
    // The same name twice (matrix jobs) with different ids, and a timed-out run.
    snapshot.check_runs = Some(vec![
        run(10, "test", "completed", Some("failure")),
        run(12, "test", "completed", Some("failure")),
        run(11, "lint", "completed", Some("success")),
        run(13, "e2e", "completed", Some("timed_out")),
    ]);
    let result = step(&snapshot, &cursors);
    let ids: Vec<u64> = check_ids(&result.events);
    assert_eq!(ids, [10, 12, 13]);
    // A rerun gets a new id and is reported again.
    let mut runs = snapshot.check_runs.clone().unwrap_or_default();
    runs.push(run(14, "test", "completed", Some("cancelled")));
    snapshot.check_runs = Some(runs);
    assert_eq!(check_ids(&step(&snapshot, &result.cursors).events), [14]);
}

fn check_ids(events: &[Event]) -> Vec<u64> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::CheckFailed { id, .. } => Some(*id),
            _ => None,
        })
        .collect()
}

#[test]
fn superseded_failures_and_new_head_failures_are_reported() {
    let mut snapshot = open_pr();
    let cursors = step(&snapshot, &Cursors::default()).cursors;
    // check-runs?filter=all keeps the failed attempt next to the passing rerun.
    snapshot.check_runs = Some(vec![
        run(20, "test", "completed", Some("failure")),
        run(21, "test", "completed", Some("success")),
    ]);
    // /statuses lists every status, newest first: pending → failure → success.
    snapshot.statuses = Some(vec![
        status(32, "ci", "success"),
        status(31, "ci", "failure"),
        status(30, "ci", "pending"),
    ]);
    let result = step(&snapshot, &cursors);
    assert_eq!(check_ids(&result.events), [20]);
    assert!(result
        .events
        .iter()
        .any(|e| matches!(e, Event::StatusFailed { id: 31, .. })));
    // A new head: its failures are new ids and get reported.
    snapshot.pull.head.sha = "fedcba987654".into();
    snapshot.check_runs = Some(vec![run(40, "test", "completed", Some("failure"))]);
    snapshot.statuses = Some(vec![status(41, "ci", "error")]);
    let next = step(&snapshot, &result.cursors);
    assert!(matches!(
        &next.events[..],
        [
            Event::CheckFailed { id: 40, sha, .. },
            Event::StatusFailed { id: 41, .. }
        ] if sha == "fedcba987654"
    ));
}

#[test]
fn own_attribution_marker_is_skipped() {
    let mut snapshot = open_pr();
    snapshot.issue_comments = Some(vec![
        comment(1, &marker("sess-1")),
        comment(2, &marker("key-1")),
        comment(3, &marker("someone-else")),
        comment(4, "plain"),
    ]);
    snapshot.reviews = Some(vec![review(5, "COMMENTED", &marker("sess-1"))]);
    let result = step(&snapshot, &Cursors::default());
    assert!(result.cursors.seen_reviews.contains(&5));
    let ids: Vec<u64> = result
        .events
        .iter()
        .filter_map(|e| match e {
            Event::Comment { id, .. } => Some(*id),
            _ => None,
        })
        .collect();
    assert_eq!(ids, [3, 4]);
    assert!(result.cursors.seen_comments.contains(&1));
    assert!(!result
        .events
        .iter()
        .any(|e| matches!(e, Event::Review { .. })));
}

#[test]
fn a_copied_marker_from_another_identity_is_still_reported() {
    let mut snapshot = open_pr();
    let outside = |id, app: Option<GithubApp>| IssueComment {
        performed_via_github_app: app,
        ..comment(id, &marker("sess-1"))
    };
    snapshot.issue_comments = Some(vec![
        outside(1, None),
        outside(2, Some(GithubApp { id: 10 })),
    ]);
    snapshot.review_comments = Some(vec![ReviewComment {
        id: 3,
        body: Some(marker("key-1")),
        user: user("bob"),
        ..ReviewComment::default()
    }]);
    let result = step(&snapshot, &Cursors::default());
    assert_eq!(comment_ids(&result), [1, 2, 3]);
}

#[test]
fn a_token_identity_matches_its_login_only() {
    let mut snapshot = open_pr();
    snapshot.issue_comments = Some(vec![
        IssueComment {
            user: user("Agent-Bot"),
            ..comment(1, &marker("sess-1"))
        },
        // A collaborator who copied the marker.
        comment(2, &marker("sess-1")),
        IssueComment {
            user: None,
            ..comment(3, &marker("sess-1"))
        },
    ]);
    let agent = SelfAuthor::Login("agent-bot".into());
    let session = WatchingSession {
        author: Some(&agent),
        ..SESSION
    };
    let result = diff(&snapshot, &Cursors::default(), session);
    assert_eq!(comment_ids(&result), [2, 3]);
    assert!(result.cursors.seen_comments.contains(&1));
}

#[test]
fn an_unknown_identity_reports_every_marked_comment() {
    let mut snapshot = open_pr();
    snapshot.issue_comments = Some(vec![comment(1, &marker("sess-1"))]);
    let session = WatchingSession {
        author: None,
        ..SESSION
    };
    let result = diff(&snapshot, &Cursors::default(), session);
    assert_eq!(comment_ids(&result), [1]);
}

fn comment_ids(diff: &Diff) -> Vec<u64> {
    diff.events
        .iter()
        .filter_map(|e| match e {
            Event::Comment { id, .. } | Event::ReviewComment { id, .. } => Some(*id),
            _ => None,
        })
        .collect()
}

#[test]
fn closure_is_the_last_event_and_ends_the_watch() {
    let mut snapshot = open_pr();
    let cursors = step(&snapshot, &Cursors::default()).cursors;
    snapshot.pull.state = "closed".into();
    snapshot.pull.merged = Some(true);
    snapshot.issue_comments = Some(vec![comment(1, "merging")]);
    snapshot.reviews = None;
    let result = step(&snapshot, &cursors);
    assert!(matches!(
        result.events.last(),
        Some(Event::Closed { merged: true })
    ));
    assert_eq!(result.events.len(), 2);
    assert!(result.terminal && result.incomplete && result.cursors.terminal);
}

#[test]
fn edited_review_changes_fingerprint_without_an_event() {
    let mut snapshot = open_pr();
    snapshot.reviews = Some(vec![review(5, "COMMENTED", "first")]);
    let cursors = step(&snapshot, &Cursors::default()).cursors;
    snapshot.reviews = Some(vec![review(5, "COMMENTED", "edited")]);
    let result = diff(&snapshot, &cursors, SESSION);
    assert!(result.events.is_empty());
    assert!(result.changed);
}

#[test]
fn baseline_marks_existing_items_and_returns_current_failures() {
    let mut snapshot = open_pr();
    snapshot.issue_comments = Some(vec![comment(1, "old")]);
    snapshot.check_runs = Some(vec![run(2, "lint", "completed", Some("failure"))]);
    snapshot.pull.mergeable = Some(false);
    let Baseline { cursors, current } = baseline(&snapshot, SESSION).expect("open");
    assert!(matches!(
        &current[..],
        [Event::CheckFailed { id: 2, .. }, Event::Conflict]
    ));
    assert!(diff(&snapshot, &cursors, SESSION).events.is_empty());
    snapshot.pull.state = "closed".into();
    assert_eq!(
        baseline(&snapshot, SESSION),
        Err(PrClosed { merged: false })
    );
}

#[test]
fn cursors_round_trip_and_reject_other_versions() {
    let cursors = step(&open_pr(), &Cursors::default()).cursors;
    let value = serde_json::to_value(&cursors).expect("serialize");
    assert_eq!(Cursors::from_value(value.clone()).expect("read"), cursors);
    let mut future = value;
    future["version"] = 2.into();
    assert!(matches!(
        Cursors::from_value(future),
        Err(CursorError::Version(2))
    ));
}
