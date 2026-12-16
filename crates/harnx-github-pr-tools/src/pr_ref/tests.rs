// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

fn pr(owner: &str, repo: &str, number: u64) -> PrRef {
    PrRef {
        owner: owner.into(),
        repo: repo.into(),
        number,
    }
}

#[test]
fn parses_pull_request_urls() {
    for url in [
        "https://github.com/dobesv/harnx/pull/3500",
        "https://github.com/dobesv/harnx/pull/3500/files",
        " https://github.com/dobesv/harnx/pull/3500#issuecomment-1 ",
        "http://ghe.example.com/dobesv/harnx/pull/3500",
    ] {
        assert_eq!(
            PrRef::from_url(url).unwrap(),
            pr("dobesv", "harnx", 3500),
            "{url}"
        );
    }
}

#[test]
fn rejects_other_urls() {
    for url in [
        "https://github.com/dobesv/harnx/issues/3500",
        "https://github.com/dobesv/harnx/pull/abc",
        "https://github.com/dobesv/harnx/pull/0",
        "https://github.com/dobesv/pull/3500",
        "ftp://github.com/dobesv/harnx/pull/1",
        "dobesv/harnx#1",
    ] {
        assert_eq!(PrRef::from_url(url), Err(PrRefError::InvalidUrl), "{url}");
    }
}

#[test]
fn target_from_each_argument_form() {
    let by_url = PrArgs {
        pr_url: Some("https://github.com/o/r/pull/7"),
        ..PrArgs::default()
    };
    assert_eq!(
        PrTarget::from_args(by_url).unwrap(),
        PrTarget::Pr(pr("o", "r", 7))
    );
    let by_number = PrArgs {
        repo: Some("o/r"),
        number: Some(7),
        ..PrArgs::default()
    };
    assert_eq!(
        PrTarget::from_args(by_number).unwrap(),
        PrTarget::Pr(pr("o", "r", 7))
    );
    let by_branch = PrArgs {
        repo: Some("o/r"),
        branch: Some("feature/x"),
        ..PrArgs::default()
    };
    assert_eq!(
        PrTarget::from_args(by_branch).unwrap(),
        PrTarget::Branch {
            owner: "o".into(),
            repo: "r".into(),
            branch: "feature/x".into()
        }
    );
}

#[test]
fn target_argument_errors() {
    assert_eq!(
        PrTarget::from_args(PrArgs::default()),
        Err(PrRefError::MissingTarget)
    );
    let repo_only = PrArgs {
        repo: Some("o/r"),
        ..PrArgs::default()
    };
    assert_eq!(
        PrTarget::from_args(repo_only),
        Err(PrRefError::MissingTarget)
    );
    let both = PrArgs {
        repo: Some("o/r"),
        number: Some(1),
        branch: Some("b"),
        ..PrArgs::default()
    };
    assert_eq!(PrTarget::from_args(both), Err(PrRefError::AmbiguousTarget));
    let url_and_repo = PrArgs {
        pr_url: Some("https://github.com/o/r/pull/7"),
        repo: Some("o/r"),
        number: Some(7),
        ..PrArgs::default()
    };
    assert_eq!(
        PrTarget::from_args(url_and_repo),
        Err(PrRefError::AmbiguousTarget)
    );
    for repo in ["o", "o/", "/r", "o/r/x", "o/r r", "../r"] {
        let args = PrArgs {
            repo: Some(repo),
            number: Some(1),
            ..PrArgs::default()
        };
        assert_eq!(
            PrTarget::from_args(args),
            Err(PrRefError::InvalidRepo),
            "{repo}"
        );
    }
    let zero = PrArgs {
        repo: Some("o/r"),
        number: Some(0),
        ..PrArgs::default()
    };
    assert_eq!(PrTarget::from_args(zero), Err(PrRefError::InvalidNumber));
    let empty_branch = PrArgs {
        repo: Some("o/r"),
        branch: Some("  "),
        ..PrArgs::default()
    };
    assert_eq!(
        PrTarget::from_args(empty_branch),
        Err(PrRefError::InvalidBranch)
    );
}

#[test]
fn branch_errors_name_the_branch_and_list_pull_requests() {
    let none = single_pull("o", "r", "b", vec![]).unwrap_err();
    assert_eq!(none.to_string(), "no open pull request for branch b in o/r");
    let several = single_pull(
        "o",
        "r",
        "b",
        vec![
            OpenPull {
                number: 1,
                html_url: "https://github.com/o/r/pull/1".into(),
            },
            OpenPull {
                number: 2,
                html_url: "https://github.com/o/r/pull/2".into(),
            },
        ],
    )
    .unwrap_err();
    assert_eq!(
        several.to_string(),
        "branch b in o/r has several open pull requests (#1 https://github.com/o/r/pull/1, \
         #2 https://github.com/o/r/pull/2); pass pr_url or number instead"
    );
}

#[test]
fn head_filter_keeps_a_fork_owner() {
    assert_eq!(head_filter("o", "feature"), "o:feature");
    assert_eq!(head_filter("o", "fork:feature"), "fork:feature");
}

#[test]
fn label_is_owner_repo_number() {
    assert_eq!(pr("o", "r", 7).label(), "o/r#7");
}
