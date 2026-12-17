// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use chrono::Utc;
use harnx_toolset::ToolInvokeError;

fn branch_args<'a>(branch: &'a str) -> PrArgs<'a> {
    PrArgs {
        repo: Some("o/r"),
        branch: Some(branch),
        ..PrArgs::default()
    }
}

fn error(result: Result<WatchTarget, ToolInvokeError>) -> String {
    match result {
        Err(ToolInvokeError::Recoverable(message)) => message,
        other => panic!("expected a recoverable error, got {other:?}"),
    }
}

fn branch(target: Result<WatchTarget, ToolInvokeError>) -> BranchRef {
    match target.unwrap() {
        WatchTarget::Branch(branch) => branch,
        other => panic!("expected a branch, got {other:?}"),
    }
}

#[test]
fn a_branch_defaults_its_head_owner_to_the_repository_owner() {
    let target = branch(WatchTarget::from_args(branch_args("feature-x"), None, None));
    assert_eq!(target.head_owner, None);
    assert_eq!(
        target.target("O"),
        BranchTarget {
            head_owner: "O".into(),
            branch: "feature-x".into(),
            base: None,
        }
    );
    assert_eq!(target.label(), "o/r@o:feature-x");
}

#[test]
fn a_fork_comes_from_head_owner_or_the_branch_prefix() {
    let given = branch(WatchTarget::from_args(
        branch_args("feature-x"),
        Some("fork"),
        Some("main"),
    ));
    let prefixed = branch(WatchTarget::from_args(
        branch_args("fork:feature-x"),
        None,
        Some("main"),
    ));
    assert_eq!(given, prefixed);
    assert_eq!(given.target("o").head_owner, "fork");
    assert_eq!(given.base.as_deref(), Some("main"));
    // The same fork written both ways is fine.
    let both = branch(WatchTarget::from_args(
        branch_args("Fork:feature-x"),
        Some("fork"),
        None,
    ));
    assert_eq!(both.head_owner.as_deref(), Some("Fork"));
}

#[test]
fn head_owner_and_base_need_a_branch() {
    let by_number = PrArgs {
        repo: Some("o/r"),
        number: Some(7),
        ..PrArgs::default()
    };
    let by_url = PrArgs {
        pr_url: Some("https://github.com/o/r/pull/7"),
        ..PrArgs::default()
    };
    for args in [by_number, by_url] {
        for (head_owner, base) in [(Some("fork"), None), (None, Some("main"))] {
            let refused = error(WatchTarget::from_args(args, head_owner, base));
            assert!(
                refused.starts_with("invalid_request: head_owner and base only go with"),
                "{refused}"
            );
        }
    }
    assert_eq!(
        WatchTarget::from_args(by_number, None, None).unwrap(),
        WatchTarget::Pr(PrRef::new("o", "r", 7).unwrap())
    );
}

#[test]
fn bad_forks_and_bases_are_rejected() {
    let conflicting = error(WatchTarget::from_args(
        branch_args("fork:feature-x"),
        Some("other"),
        None,
    ));
    assert!(
        conflicting.starts_with("invalid_request: branch names fork fork but head_owner is other"),
        "{conflicting}"
    );
    for (branch, head_owner, base) in [
        ("fork:", None, None),
        ("feature-x", Some("not a login"), None),
        ("bad owner:feature-x", None, None),
        ("feature-x", None, Some(" ")),
        ("feature-x", None, Some("a\nb")),
    ] {
        let refused = error(WatchTarget::from_args(
            branch_args(branch),
            head_owner,
            base,
        ));
        assert!(
            refused.starts_with("invalid_request:"),
            "{branch}: {refused}"
        );
    }
}

#[test]
fn a_branch_matches_its_watches_by_head_and_optionally_base() {
    let watch = |head_owner: &str, branch: &str, base: Option<&str>| PrWatch {
        version: 1,
        storage_key: "k".into(),
        session_id: "s".into(),
        agent: None,
        session_created_at: Utc::now(),
        owner: "o".into(),
        repo: "r".into(),
        branch: Some(BranchTarget {
            head_owner: head_owner.into(),
            branch: branch.into(),
            base: base.map(str::to_owned),
        }),
        number: None,
        pr_url: None,
        route: serde_json::Value::Null,
        created_at: Utc::now(),
        expires_at: Utc::now(),
        generation: "g".into(),
        batch_seq: 0,
        pending: None,
        cursors: serde_json::Value::Null,
        last_error: None,
        last_activity_at: Utc::now(),
        next_poll_at: Utc::now(),
    };
    let any_base = branch(WatchTarget::from_args(
        PrArgs {
            repo: Some("O/R"),
            branch: Some("feature-x"),
            ..PrArgs::default()
        },
        None,
        None,
    ));
    assert!(any_base.matches(&watch("o", "feature-x", None)));
    assert!(any_base.matches(&watch("O", "feature-x", Some("main"))));
    assert!(!any_base.matches(&watch("o", "Feature-X", None)));
    assert!(!any_base.matches(&watch("fork", "feature-x", None)));
    let release = branch(WatchTarget::from_args(
        branch_args("feature-x"),
        None,
        Some("release"),
    ));
    assert!(release.matches(&watch("o", "feature-x", Some("release"))));
    assert!(!release.matches(&watch("o", "feature-x", Some("main"))));
    assert!(!release.matches(&watch("o", "feature-x", None)));
}

#[test]
fn a_fork_branch_matches_only_watches_of_that_fork() {
    let watch = |head_owner: &str| PrWatch {
        branch: Some(BranchTarget {
            head_owner: head_owner.into(),
            branch: "feature-x".into(),
            base: None,
        }),
        ..waiting_watch()
    };
    for target in [
        branch(WatchTarget::from_args(
            branch_args("feature-x"),
            Some("fork"),
            None,
        )),
        branch(WatchTarget::from_args(
            branch_args("fork:feature-x"),
            None,
            None,
        )),
    ] {
        assert!(target.matches(&watch("fork")));
        assert!(target.matches(&watch("FORK")));
        assert!(
            !target.matches(&watch("o")),
            "the repo owner isn't the fork"
        );
        assert!(!target.matches(&watch("other")));
    }
}

fn waiting_watch() -> PrWatch {
    PrWatch {
        version: 1,
        storage_key: "k".into(),
        session_id: "s".into(),
        agent: None,
        session_created_at: Utc::now(),
        owner: "o".into(),
        repo: "r".into(),
        branch: None,
        number: None,
        pr_url: None,
        route: serde_json::Value::Null,
        created_at: Utc::now(),
        expires_at: Utc::now(),
        generation: "g".into(),
        batch_seq: 0,
        pending: None,
        cursors: serde_json::Value::Null,
        last_error: None,
        last_activity_at: Utc::now(),
        next_poll_at: Utc::now(),
    }
}
