// SPDX-License-Identifier: MIT OR Apache-2.0

//! Admission when the whole cache root is full, and growth bounds of an accepted publication.

use crate::cache_quota::{forced_refresh, import_unpublished_pin, root_bytes};
use crate::fixtures::{advance_feature, git, request, Fixture};
use harnx_review::{model::Source, Service};
use std::{path::Path, sync::atomic::Ordering::SeqCst, time::Duration};

const PERMANENT: &str = "cache full; unbound repositories require operator removal";

/// Untrusted occupancy blocks growth, but a published clone that is only due for a
/// freshness refresh still answers. Work that needs the growth stays terminal.
#[tokio::test]
async fn permanent_capacity_does_not_fail_an_optional_refresh() {
    let f = Fixture::new().await;
    let mut config = f.config("stale-ready");
    config.limits.fetch_interval = Duration::ZERO;
    config.limits.max_repositories = 1;
    let root = config.cache_root.clone();
    let service = Service::new(config, f.github()).await.unwrap();
    let old = service.compare(request(&f), 42).await.unwrap();
    let repo = old.snapshot.repo.clone();
    let unbound = root.join("999");
    std::fs::create_dir(&unbound).unwrap();
    let next = advance_feature(&f).await;
    let fetches = service.git.metrics.fetches.load(SeqCst);

    let served = service.compare(request(&f), 42).await.unwrap();
    assert_eq!(served.snapshot.head_sha, old.snapshot.head_sha);

    let mut handle = service.cache.acquire(&repo, Source::Github).await.unwrap();
    let forced = service.cache.refresh(&mut handle, &repo, true).await;
    assert_eq!(forced.unwrap_err().message, PERMANENT);
    handle = service.cache.acquire(&repo, Source::Github).await.unwrap();
    let pin = service
        .cache
        .ensure_commits(&mut handle, &repo, &[&next])
        .await;
    assert_eq!(pin.unwrap_err().message, PERMANENT);
    drop(handle);
    f.state.id.store(43, SeqCst);
    let cold = service.compare(request(&f), 43).await;
    assert_eq!(cold.unwrap_err().message, PERMANENT);
    assert_eq!(service.git.metrics.fetches.load(SeqCst), fetches);

    f.state.id.store(42, SeqCst);
    std::fs::remove_dir(&unbound).unwrap();
    let refreshed = service.compare(request(&f), 42).await.unwrap();
    assert_eq!(refreshed.snapshot.head_sha, next);
}

/// A proof that fits its repository but not the root is refused while the peer is read,
/// and evicts that peer once it is idle.
#[tokio::test]
async fn metadata_only_pin_must_fit_the_aggregate_cache_limit() {
    let f = Fixture::new().await;
    let config = f.config("pin-aggregate");
    let reference = Service::new(config.clone(), f.github()).await.unwrap();
    let repo = reference
        .compare(request(&f), 42)
        .await
        .unwrap()
        .snapshot
        .repo;
    f.state.id.store(43, SeqCst);
    let peer = reference.compare(request(&f), 43).await.unwrap();
    f.state.id.store(42, SeqCst);
    let live = config.cache_root.join("42");
    let peer_path = config.cache_root.join("43");
    let oid = import_unpublished_pin(&f, &live).await;
    let mut config = config;
    // One byte short of the new proof ref, with ample room under the repository cap.
    config.limits.max_cache_bytes = root_bytes(&live).await + root_bytes(&peer_path).await + 40;
    config.limits.max_repo_bytes = config.limits.max_cache_bytes;
    let service = Service::new(config, f.github()).await.unwrap();
    let reader = service
        .cache
        .acquire(&peer.snapshot.repo, Source::Github)
        .await
        .unwrap();
    let writer = service.cache.elect(42).await.unwrap();
    let rejected = service.cache.fetch_commit(&writer, &repo, &oid).await;
    assert_eq!(
        rejected.unwrap_err().message,
        "cache full; active repositories cannot be evicted"
    );
    let ready = service.cache.commit_ready(&live, false, &oid);
    assert!(!ready.await.unwrap(), "rejected proof became readable");
    assert!(live.is_dir() && peer_path.is_dir());

    drop(reader);
    service
        .cache
        .fetch_commit(&writer, &repo, &oid)
        .await
        .unwrap();
    let ready = service.cache.commit_ready(&live, false, &oid);
    assert!(ready.await.unwrap());
    assert!(!peer_path.exists(), "the idle peer makes room");
    assert_eq!(service.git.metrics.fetches.load(SeqCst), 0);
}

/// Admission charges a fixed size for each existing reflog and nothing for new ones, so
/// the clone's own config must not lengthen the identity or turn logging on.
#[tokio::test]
async fn publication_ignores_conflicting_reflog_and_identity_config() {
    let f = Fixture::new().await;
    let (service, old) = f.comparison("reflog-config").await;
    let live = service.cache.config().cache_root.join("42");
    let long = "x".repeat(300);
    for (key, value) in [
        ("core.logAllRefUpdates", "always"),
        ("user.name", &long),
        ("user.email", &long),
        ("committer.name", &long),
        ("committer.email", &long),
    ] {
        git(&live, &["config", key, value]).await;
    }
    let log = live.join("logs/refs/remotes/origin/main");
    std::fs::create_dir_all(log.parent().unwrap()).unwrap();
    std::fs::write(&log, b"").unwrap();
    let previous = git(&live, &["rev-parse", "refs/remotes/origin/main"]).await;
    let next = advance_feature(&f).await;
    for branch in ["refs/heads/main", "refs/heads/added"] {
        git(&f.remote, &["update-ref", branch, &next]).await;
    }

    forced_refresh(service, old.snapshot.repo).await.unwrap();

    for branch in ["main", "added"] {
        let reference = format!("refs/remotes/origin/{branch}");
        assert_eq!(git(&live, &["rev-parse", &reference]).await, next);
    }
    let entry = std::fs::read_to_string(&log).unwrap();
    let identity = format!("{previous} {next} harnx-review <cache@localhost> ");
    assert!(entry.starts_with(&identity), "{entry}");
    assert_eq!(entry.lines().count(), 1);
    // The largest timestamp, a timezone and the separators.
    assert!(entry.len() <= identity.len() + "18446744073709551615 +0000\t\n".len());
    assert_eq!(files_below(&live.join("logs")), [log]);
}

fn files_below(directory: &Path) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(files_below(&path));
        } else {
            files.push(path);
        }
    }
    files
}
