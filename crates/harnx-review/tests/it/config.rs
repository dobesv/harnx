// SPDX-License-Identifier: MIT OR Apache-2.0

use harnx_review::config::{Limits, LocalRepo, ServiceConfig, SourceMode};
use std::{path::PathBuf, time::Duration};

fn config(bindings: &[&str]) -> ServiceConfig {
    ServiceConfig {
        public_base: "https://review.example/review".parse().unwrap(),
        cache_root: PathBuf::from("cache"),
        source_mode: SourceMode::ConfiguredLocal,
        local_repos: bindings
            .iter()
            .map(|value| value.parse().unwrap())
            .collect(),
        local_root: Some(PathBuf::from("checkouts")),
        web_assets: None,
        limits: Limits::default(),
        askpass: PathBuf::from("harnx-review"),
    }
}

#[test]
fn local_repo_parser_preserves_name_id_and_path() {
    for (binding, path, id) in [
        ("Owner/Repo@42=checkouts/repo", "checkouts/repo", 42),
        (
            "owner/repo@18446744073709551615=/work/repo with spaces=a",
            "/work/repo with spaces=a",
            u64::MAX,
        ),
        ("owner/repo@1=C:\\work\\repo", "C:\\work\\repo", 1),
    ] {
        let local: LocalRepo = binding.parse().unwrap();
        assert_eq!(local.repo.full_name(), binding.split_once('@').unwrap().0);
        assert_eq!(local.expected_id, id);
        assert_eq!(local.path, PathBuf::from(path));
    }
}

#[test]
fn local_repo_parser_rejects_incomplete_unsafe_and_unbound_mappings() {
    for binding in [
        "owner/repo@42",
        "owner/repo=path",
        "owner@42=path",
        "owner/repo@0=path",
        "owner/repo@42=",
        "owner/repo@=path",
        "owner/repo@-1=path",
        "owner/repo@not-an-id=path",
        "owner/repo@18446744073709551616=path",
        "/repo@42=path",
        "owner/@42=path",
        "owner/repo/extra@42=path",
        "../repo@42=path",
        "owner/..@42=path",
        "owner/repo@other@42=path",
    ] {
        assert!(
            binding.parse::<LocalRepo>().is_err(),
            "accepted {binding:?}"
        );
    }
}

#[test]
fn service_config_accepts_distinct_bindings_and_normalizes_public_prefix() {
    let mut config = config(&["owner/repo@42=repo", "owner/other@43=other"]);
    config.validate().unwrap();
    assert_eq!(
        config.public_base.as_str(),
        "https://review.example/review/"
    );
    assert_eq!(config.prefix(), "/review");
    config.validate().unwrap();
    assert_eq!(config.public_base.path(), "/review/");
    config.public_base = "http://127.0.0.1:8086/".parse().unwrap();
    config.local_repos.clear();
    config.validate().unwrap();
    assert_eq!(config.prefix(), "");
}

#[test]
fn service_config_rejects_duplicate_names_or_immutable_ids() {
    for bindings in [
        ["owner/repo@42=first", "owner/repo@43=second"],
        ["owner/repo@42=first", "owner/renamed@42=second"],
        ["owner/repo@42=first", "owner/repo@42=first"],
    ] {
        assert_eq!(
            config(&bindings).validate().unwrap_err().to_string(),
            "duplicate local repository binding"
        );
    }
    let mut config = config(&["owner/repo@42=repo"]);
    config.local_repos[0].repo.owner = "../escape".into();
    assert!(
        config.validate().is_err(),
        "struct construction must not bypass name validation"
    );
}

#[test]
fn service_config_rejects_invalid_public_base_and_limits() {
    for base in [
        "http://review.example/review",
        "https://user:secret@review.example/",
        "https://review.example/?query=1",
        "https://review.example/#fragment",
        "https://review.example/review/*",
        "https://review.example/review/%2f",
    ] {
        let mut config = config(&[]);
        config.public_base = base.parse().unwrap();
        assert!(config.validate().is_err(), "accepted {base}");
    }
    let mut config = config(&[]);
    config.limits.git_processes = 0;
    assert!(
        config.validate().is_err(),
        "ServiceConfig must enforce Limits validation"
    );
}

#[test]
fn limits_accept_positive_minima_equal_storage_and_disabled_fetch_throttle() {
    Limits::default().validate().unwrap();
    Limits {
        git_timeout: Duration::from_nanos(1),
        git_processes: 1,
        git_output_bytes: 1,
        max_file_bytes: 1,
        max_files: 1,
        max_tree_files: 1,
        max_worktree_bytes: 1,
        max_repo_bytes: 1,
        max_cache_bytes: 1,
        max_repositories: 1,
        cache_idle_ttl: Duration::from_nanos(1),
        fetch_interval: Duration::ZERO,
        fetch_timeout: Duration::from_nanos(1),
        prepare_wait: Duration::ZERO,
        writer_jobs: 1,
        failure_backoff: Duration::ZERO,
    }
    .validate()
    .unwrap();
}

#[test]
fn limits_reject_each_zero_bound_and_cache_smaller_than_repository() {
    type InvalidLimit = (&'static str, fn(&mut Limits));
    let cases: [InvalidLimit; 13] = [
        ("git_processes", |l| l.git_processes = 0),
        ("git_output_bytes", |l| l.git_output_bytes = 0),
        ("max_file_bytes", |l| l.max_file_bytes = 0),
        ("max_files", |l| l.max_files = 0),
        ("max_tree_files", |l| l.max_tree_files = 0),
        ("max_repositories", |l| l.max_repositories = 0),
        ("writer_jobs", |l| l.writer_jobs = 0),
        ("max_worktree_bytes", |l| l.max_worktree_bytes = 0),
        ("max_repo_bytes", |l| l.max_repo_bytes = 0),
        ("max_cache_bytes", |l| l.max_cache_bytes = 0),
        ("git_timeout", |l| l.git_timeout = Duration::ZERO),
        ("cache_idle_ttl", |l| l.cache_idle_ttl = Duration::ZERO),
        ("cache below repository", |l| {
            l.max_cache_bytes = l.max_repo_bytes - 1
        }),
    ];
    for (name, invalidate) in cases {
        let mut limits = Limits::default();
        invalidate(&mut limits);
        assert_eq!(
            limits.validate().unwrap_err().to_string(),
            "resource limits must be positive; cache size must cover repository size",
            "accepted {name}"
        );
    }
}
