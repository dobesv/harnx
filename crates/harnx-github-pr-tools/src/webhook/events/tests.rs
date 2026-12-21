// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use chrono::{TimeZone, Utc};
use harnx_blob_store::pr_watches::{BranchTarget, PrWatch, RECORD_VERSION};
use serde_json::{json, Value};

fn repository() -> Value {
    json!({"id": 1, "name": "Widgets", "owner": {"login": "Acme", "id": 2}})
}

fn number(n: u64) -> Target {
    Target::PrNumber {
        owner: "Acme".into(),
        repo: "Widgets".into(),
        number: n,
    }
}

fn head(head_owner: &str) -> Target {
    head_in("Acme", "Widgets", head_owner, "feature-x")
}

fn head_in(owner: &str, repo: &str, head_owner: &str, branch: &str) -> Target {
    Target::PrHead {
        owner: owner.into(),
        repo: repo.into(),
        head_owner: head_owner.into(),
        branch: branch.into(),
        base: "main".into(),
    }
}

fn of(event: &str, body: Value) -> Vec<Target> {
    targets(event, &serde_json::to_vec(&body).unwrap()).unwrap()
}

fn pull_request_body(head_repo: Value) -> Value {
    json!({
        "action": "opened",
        "number": 42,
        "repository": repository(),
        "sender": {"login": "alice"},
        "pull_request": {
            "number": 42,
            "title": "ignored",
            "head": {"ref": "feature-x", "sha": "abc", "repo": head_repo, "user": {"login": "alice"}},
            "base": {"ref": "main", "sha": "def", "repo": repository()},
        },
    })
}

#[test]
fn pull_request_targets_the_number_and_the_head() {
    let body = pull_request_body(json!({"name": "widgets", "owner": {"login": "bob"}}));
    assert_eq!(of("pull_request", body), [number(42), head("bob")]);
}

#[test]
fn pull_request_from_a_deleted_fork_uses_the_head_user() {
    let body = pull_request_body(Value::Null);
    assert_eq!(of("pull_request", body), [number(42), head("alice")]);
}

#[test]
fn review_events_target_the_pull_request_number() {
    let body = json!({
        "action": "submitted",
        "repository": repository(),
        "pull_request": {"number": 7, "head": {"ref": "x"}},
        "review": {"body": "ignored"},
    });
    for event in [
        "pull_request_review",
        "pull_request_review_comment",
        "pull_request_review_thread",
    ] {
        assert_eq!(of(event, body.clone()), [number(7)], "{event}");
    }
}

#[test]
fn issue_comment_targets_only_pull_requests() {
    let on_pull = json!({
        "action": "created",
        "repository": repository(),
        "issue": {"number": 9, "pull_request": {"url": "https://api.github.com/x"}},
        "comment": {"body": "ignored"},
    });
    assert_eq!(of("issue_comment", on_pull), [number(9)]);
    let on_issue = json!({"repository": repository(), "issue": {"number": 9}});
    assert_eq!(of("issue_comment", on_issue), []);
    let null_pull =
        json!({"repository": repository(), "issue": {"number": 9, "pull_request": null}});
    assert_eq!(of("issue_comment", null_pull), []);
}

#[test]
fn check_events_target_every_listed_pull_request() {
    let run = json!({
        "repository": repository(),
        "check_run": {"pull_requests": [{"number": 3, "id": 1}, {"number": 4}]},
    });
    assert_eq!(of("check_run", run), [number(3), number(4)]);
    let suite =
        json!({"repository": repository(), "check_suite": {"pull_requests": [{"number": 5}]}});
    assert_eq!(of("check_suite", suite), [number(5)]);
    let fork = json!({"repository": repository(), "check_run": {"pull_requests": []}});
    assert_eq!(of("check_run", fork), []);
}

#[test]
fn unhandled_events_are_ignored_without_parsing() {
    for event in ["ping", "push", "status", "made-up"] {
        assert_eq!(targets(event, b"not json").unwrap(), [], "{event}");
    }
}

#[test]
fn malformed_handled_events_are_errors() {
    for event in [
        "pull_request",
        "pull_request_review",
        "issue_comment",
        "check_run",
        "check_suite",
    ] {
        assert!(targets(event, b"{not json").is_err(), "{event}");
        assert!(targets(event, b"{}").is_err(), "{event}");
    }
    let missing_number = json!({"repository": repository(), "pull_request": {}});
    let error = targets(
        "pull_request_review",
        &serde_json::to_vec(&missing_number).unwrap(),
    )
    .unwrap_err();
    assert!(
        format!("{error:#}").contains("pull_request_review"),
        "{error:#}"
    );
}

fn watch(number: Option<u64>, branch: Option<BranchTarget>) -> PrWatch {
    let at = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
    PrWatch {
        version: RECORD_VERSION,
        storage_key: "s".into(),
        session_id: "s".into(),
        agent: None,
        session_created_at: at,
        owner: "acme".into(),
        repo: "widgets".into(),
        branch,
        pr_url: number.map(|n| format!("https://github.com/acme/widgets/pull/{n}")),
        number,
        route: Value::Null,
        created_at: at,
        expires_at: at,
        generation: "g".into(),
        batch_seq: 0,
        pending: None,
        cursors: Value::Null,
        last_error: None,
        last_activity_at: at,
        next_poll_at: at,
    }
}

fn branch(head_owner: &str, base: Option<&str>) -> Option<BranchTarget> {
    Some(BranchTarget {
        head_owner: head_owner.into(),
        branch: "feature-x".into(),
        base: base.map(str::to_owned),
    })
}

#[test]
fn numbers_match_bound_watches_case_insensitively() {
    assert!(number(42).matches(&watch(Some(42), None)));
    assert!(number(42).matches(&watch(Some(42), branch("bob", None))));
    assert!(!number(43).matches(&watch(Some(42), None)));
    assert!(!number(42).matches(&watch(None, branch("bob", None))));
    let other_repo = Target::PrNumber {
        owner: "Acme".into(),
        repo: "gadgets".into(),
        number: 42,
    };
    assert!(!other_repo.matches(&watch(Some(42), None)));
}

#[test]
fn heads_match_waiting_branch_watches() {
    assert!(head("bob").matches(&watch(None, branch("BOB", Some("main")))));
    assert!(head("bob").matches(&watch(None, branch("bob", None))));
    assert!(!head("bob").matches(&watch(None, branch("bob", Some("develop")))));
    assert!(!head("alice").matches(&watch(None, branch("bob", None))));
    assert!(
        !head("bob").matches(&watch(Some(42), branch("bob", None))),
        "a bound watch follows its number"
    );
    let other_branch = head_in("acme", "widgets", "bob", "Feature-X");
    assert!(!other_branch.matches(&watch(None, branch("bob", None))));
    for (owner, repo) in [("other", "widgets"), ("acme", "gadgets")] {
        assert!(
            !head_in(owner, repo, "bob", "feature-x").matches(&watch(None, branch("bob", None))),
            "{owner}/{repo} is another repository"
        );
    }
}
