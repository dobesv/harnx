// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::fixtures::{git, request, Fixture};
use harnx_review::{config::ServiceConfig, git::directory_bytes, model::Source, Service};
use sha2::{Digest, Sha256};
use std::{path::Path, sync::atomic::Ordering::SeqCst, time::Duration};

const REPO_CAP: u64 = 64 * 1024;

fn bounded_config(f: &Fixture) -> ServiceConfig {
    let mut config = f.config("quota");
    config.limits.max_repo_bytes = REPO_CAP;
    config.limits.max_cache_bytes = 3 * REPO_CAP;
    config.limits.fetch_interval = Duration::from_secs(3600);
    config
}

pub(super) async fn push_growth(f: &Fixture) -> String {
    // Distinct digests keep the real Git pack larger than the cap after compression.
    let payload: Vec<_> = (0..4096u32)
        .flat_map(|n| Sha256::digest(n.to_le_bytes()))
        .collect();
    tokio::fs::write(f.checkout.join("growth"), payload)
        .await
        .unwrap();
    git(&f.checkout, &["add", "growth"]).await;
    git(&f.checkout, &["commit", "-m", "fixture growth"]).await;
    f.push().await;
    git(&f.checkout, &["rev-parse", "HEAD"]).await
}

async fn root_bytes(path: &Path) -> u64 {
    directory_bytes(path, u64::MAX).await.unwrap()
}

// The same quota governs a forced branch refresh and acquisition of a missing exact pin.
async fn rejected_warm_growth(exact_pin: bool) {
    let f = Fixture::new().await;
    let mut config = bounded_config(&f);
    if !exact_pin {
        // No throttle window, so the unknown branch name refetches the inventory.
        config.limits.fetch_interval = Duration::ZERO;
    }
    let root = config.cache_root.clone();
    let service = Service::new(config, f.github()).await.unwrap();
    let old = service.compare(request(&f), 42).await.unwrap();
    let live = root.join("42");
    assert!(root_bytes(&live).await < REPO_CAP);
    let oid = push_growth(&f).await;
    let mut compare = request(&f);
    compare.head = if exact_pin {
        oid.clone()
    } else {
        "new-branch".into()
    };
    if !exact_pin {
        git(&f.remote, &["update-ref", "refs/heads/new-branch", &oid]).await;
    }
    let fetches = service.git.metrics.fetches.load(SeqCst);
    // A reader of the published clone keeps it on disk; the writer condemns it before
    // publishing any ref and deletes it only after that reader finishes.
    let reader = service
        .cache
        .acquire(&old.snapshot.repo, Source::Github)
        .await
        .unwrap();
    let published_before = git(
        &live,
        &["for-each-ref", "--format=%(objectname) %(refname)"],
    )
    .await;
    let rejected = {
        let service = service.clone();
        tokio::spawn(async move { service.compare(compare, 42).await })
    };
    let condemned = root.join(".failures/42.condemned");
    tokio::time::timeout(Duration::from_secs(30), async {
        while !condemned.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the oversized clone is condemned");
    assert!(live.is_dir(), "deletion waits for readers");
    assert_eq!(
        git(
            &live,
            &["for-each-ref", "--format=%(objectname) %(refname)"]
        )
        .await,
        published_before,
        "no ref is published after the clone outgrew the cap"
    );
    drop(reader);
    let result = tokio::time::timeout(Duration::from_secs(30), rejected)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert_eq!(result.message, "repository disk limit exceeded");
    assert!(!condemned.exists());
    assert_eq!(service.git.metrics.fetches.load(SeqCst), fetches + 1);
    assert!(!live.exists(), "rejected mutation must not be reusable");
    assert!(
        root_bytes(&root).await < REPO_CAP,
        "staging bytes reclaimed"
    );

    assert_eq!(
        service.compare(request(&f), 42).await.unwrap_err().code,
        "resource_limit"
    );
    assert!(
        !live.exists(),
        "cold retry must not publish oversized roots either"
    );
    git(
        &f.remote,
        &["update-ref", "refs/heads/feature/name", &f.feature],
    )
    .await;
    if !exact_pin {
        git(&f.remote, &["update-ref", "-d", "refs/heads/new-branch"]).await;
    }
    let rebuilt = service.compare(request(&f), 42).await.unwrap();
    assert_eq!(rebuilt.snapshot.head_sha, old.snapshot.head_sha);
    let published = git(
        &live,
        &[
            "for-each-ref",
            "--format=%(objectname)",
            "refs/harnx-review/published/",
        ],
    )
    .await;
    assert!(!published.contains(&oid));
    assert!(root_bytes(&live).await <= REPO_CAP);
}

#[tokio::test]
async fn warm_branch_growth_reclaims_rejected_bytes_then_rebuilds_certified_heads() {
    rejected_warm_growth(false).await;
}

#[tokio::test]
async fn warm_exact_pin_growth_reclaims_rejected_bytes_and_publication_root() {
    rejected_warm_growth(true).await;
}

#[tokio::test]
async fn already_oversized_active_reservation_is_refused_without_evicting_or_undercounting() {
    let f = Fixture::new().await;
    let mut config = bounded_config(&f);
    config.limits.max_cache_bytes = 2 * REPO_CAP;
    let service = Service::new(config, f.github()).await.unwrap();
    f.state.id.store(43, SeqCst);
    let peer_repo = service
        .compare(request(&f), 43)
        .await
        .unwrap()
        .snapshot
        .repo;
    f.state.id.store(42, SeqCst);
    let repo = service
        .compare(request(&f), 42)
        .await
        .unwrap()
        .snapshot
        .repo;
    let mut active = service.cache.acquire(&repo, Source::Github).await.unwrap();
    // A second reader keeps the condemned clone on disk until it finishes.
    let reader = service.cache.acquire(&repo, Source::Github).await.unwrap();
    let filler = active.path.join("oversized-fixture");
    tokio::fs::File::create(&filler)
        .await
        .unwrap()
        .set_len(2 * REPO_CAP)
        .await
        .unwrap();
    let fetches = service.git.metrics.fetches.load(SeqCst);
    let rejected = {
        let service = service.clone();
        let repo = repo.clone();
        tokio::spawn(async move { service.cache.refresh(&mut active, &repo, true).await })
    };
    let condemned = f.root.path().join("quota/.failures/42.condemned");
    tokio::time::timeout(Duration::from_secs(10), async {
        while !condemned.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the oversized clone is condemned");
    assert_eq!(
        service.git.metrics.fetches.load(SeqCst),
        fetches,
        "reject before fetching"
    );
    assert!(
        f.root.path().join("quota/43").is_dir(),
        "evicting peers cannot fix an oversized repository"
    );
    assert!(filler.is_file(), "deletion waits for readers");
    assert_eq!(
        service
            .cache
            .acquire(&repo, Source::Github)
            .await
            .err()
            .unwrap()
            .message,
        "repository disk limit exceeded",
        "no new reader is admitted to a condemned clone"
    );
    let mut peer = service
        .cache
        .acquire(&peer_repo, Source::Github)
        .await
        .unwrap();
    f.state.id.store(43, SeqCst);
    assert_eq!(
        service
            .cache
            .refresh(&mut peer, &peer_repo, true)
            .await
            .unwrap_err()
            .code,
        "preparing",
        "admission still counts the condemned bytes on disk"
    );
    drop(reader);
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(10), rejected)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err()
            .code,
        "resource_limit"
    );
    assert!(!filler.exists());
    assert!(!condemned.exists());
    service
        .cache
        .refresh(&mut peer, &peer_repo, true)
        .await
        .unwrap();
    assert_eq!(
        git(
            &peer.path,
            &["rev-parse", "refs/remotes/origin/feature/name"]
        )
        .await,
        f.feature
    );
}

async fn push_small(f: &Fixture) -> String {
    tokio::fs::write(f.checkout.join("small"), "small change\n")
        .await
        .unwrap();
    git(&f.checkout, &["add", "small"]).await;
    git(&f.checkout, &["commit", "-m", "small change"]).await;
    f.push().await;
    git(&f.checkout, &["rev-parse", "HEAD"]).await
}

#[tokio::test]
async fn cancelled_warm_update_never_exposes_unpublished_objects_to_next_handle() {
    let f = Fixture::new().await;
    let service = Service::new(bounded_config(&f), f.github()).await.unwrap();
    let repo = service
        .compare(request(&f), 42)
        .await
        .unwrap()
        .snapshot
        .repo;
    let active = service.cache.acquire(&repo, Source::Github).await.unwrap();
    let live = active.path.clone();
    let next = push_small(&f).await;
    f.state.hold_git.store(true, SeqCst);
    let update = {
        let service = service.clone();
        let repo = repo.clone();
        tokio::spawn(async move {
            let mut handle = active;
            service.cache.refresh(&mut handle, &repo, true).await
        })
    };
    tokio::time::timeout(Duration::from_secs(10), f.state.entered_git.notified())
        .await
        .unwrap();
    assert!(
        live.is_dir(),
        "the clone is updated in place, never moved away"
    );
    // Readers don't wait for the writer and see only what was published.
    let reader = tokio::time::timeout(
        Duration::from_secs(5),
        service.cache.acquire(&repo, Source::Github),
    )
    .await
    .expect("readers are not blocked by a writer")
    .unwrap();
    assert_eq!(
        git(
            &reader.path,
            &["rev-parse", "refs/remotes/origin/feature/name"]
        )
        .await,
        f.feature
    );
    drop(reader);
    update.abort();
    assert!(update.await.unwrap_err().is_cancelled());
    f.state.hold_git.store(false, SeqCst);
    f.state.release_git.notify_waiters();
    // The next writer waits for the cancelled one's git to be reaped, then publishes.
    let mut handle = tokio::time::timeout(
        Duration::from_secs(10),
        service.cache.acquire(&repo, Source::Github),
    )
    .await
    .unwrap()
    .unwrap();
    tokio::time::timeout(
        Duration::from_secs(30),
        service.cache.refresh(&mut handle, &repo, true),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        git(
            &handle.path,
            &["rev-parse", "refs/remotes/origin/feature/name"]
        )
        .await,
        next
    );
    assert!(root_bytes(live.parent().unwrap()).await < 3 * REPO_CAP);
}

#[tokio::test]
async fn startup_reclaims_abandoned_stage_and_oversized_bound_clone_but_not_unbound_files() {
    let f = Fixture::new().await;
    let config = bounded_config(&f);
    let root = config.cache_root.clone();
    let service = Service::new(config.clone(), f.github()).await.unwrap();
    service.compare(request(&f), 42).await.unwrap();
    drop(service);
    // A dead writer's stage; an old-layout residue and unknown names are left alone.
    let residue = root.join(".clone-42-AbCdEfGhIjKlMnOp");
    let legacy = root.join(".clone-update-interrupted");
    let unknown = root.join("999");
    for path in [&residue, &legacy, &unknown] {
        tokio::fs::create_dir(path).await.unwrap();
    }
    for path in [root.join("42"), residue.clone(), unknown.clone()] {
        tokio::fs::File::create(path.join("fixture-data"))
            .await
            .unwrap()
            .set_len(REPO_CAP + 1)
            .await
            .unwrap();
    }
    let restarted = Service::new(config, f.github()).await.unwrap();
    assert!(!residue.exists() && !root.join("42").exists());
    assert!(unknown.join("fixture-data").exists());
    assert!(legacy.is_dir());
    assert_eq!(
        restarted
            .compare(request(&f), 42)
            .await
            .unwrap()
            .snapshot
            .head_sha,
        f.feature
    );
    assert!(root_bytes(&root).await <= 3 * REPO_CAP);
}

#[tokio::test]
async fn warm_preflight_identity_failure_keeps_last_verified_pins() {
    let f = Fixture::new().await;
    let (service, old) = f.comparison("quota").await;
    let repo = &old.snapshot.repo;
    let mut active = service.cache.acquire(repo, Source::Github).await.unwrap();
    let fetches = service.git.metrics.fetches.load(SeqCst);
    f.state.id.store(repo.id + 1, SeqCst);
    assert_eq!(
        service
            .cache
            .refresh(&mut active, repo, true)
            .await
            .unwrap_err()
            .code,
        "repository_access_denied"
    );
    assert_eq!(service.git.metrics.fetches.load(SeqCst), fetches);
    assert_eq!(
        git(
            &active.path,
            &[
                "rev-parse",
                &format!("refs/harnx-review/published/{}", f.feature)
            ]
        )
        .await,
        f.feature
    );
}

/// Current branch heads can still fit after an oversized historical pin deleted the clone.
/// Only the pin is backed off; absence alone must not create a host-wide clone failure.
#[tokio::test]
async fn oversized_pin_backoff_does_not_block_rebuilding_current_heads() {
    let f = Fixture::new().await;
    let mut config = bounded_config(&f);
    config.limits.failure_backoff = Duration::from_secs(600);
    let root = config.cache_root.clone();
    let service = Service::new_shared(config.clone(), f.github())
        .await
        .unwrap();
    let old = service.compare(request(&f), 42).await.unwrap();
    let oid = push_growth(&f).await;
    git(&f.remote, &["update-ref", "refs/tags/historical", &oid]).await;
    git(
        &f.remote,
        &["update-ref", "refs/heads/feature/name", &f.feature],
    )
    .await;
    let mut pin = request(&f);
    pin.base = Some(f.base.clone());
    pin.head = oid.clone();
    pin.repo_id = Some(42);
    pin.merge_base_sha = Some(git(&f.checkout, &["merge-base", &f.base, &oid]).await);
    let error = service.compare(pin.clone(), 42).await.unwrap_err();
    assert_eq!(error.message, "repository disk limit exceeded");
    assert!(!root.join("42").exists());
    assert!(!root.join(".failures/42.json").exists());
    let peer = Service::new_shared(config, f.github()).await.unwrap();
    assert_eq!(
        peer.compare(request(&f), 42)
            .await
            .unwrap()
            .snapshot
            .head_sha,
        old.snapshot.head_sha
    );
    let fetches = service.git.metrics.fetches.load(SeqCst);
    let repeated = service.compare(pin, 42).await.unwrap_err();
    assert_eq!(
        (repeated.code, repeated.message),
        (error.code, error.message)
    );
    assert_eq!(
        service.git.metrics.fetches.load(SeqCst),
        fetches,
        "bad pin lost its own backoff"
    );
    assert_eq!(
        service
            .compare(request(&f), 42)
            .await
            .unwrap()
            .snapshot
            .head_sha,
        f.feature
    );
}

/// Admission blocked by a reader is contention, not a 180-second repository failure.
#[tokio::test]
async fn full_cache_reader_contention_retries_without_failure_backoff() {
    let f = Fixture::new().await;
    let mut config = bounded_config(&f);
    config.limits.max_repositories = 1;
    config.limits.failure_backoff = Duration::from_secs(600);
    let root = config.cache_root.clone();
    let owner = Service::new_shared(config.clone(), f.github())
        .await
        .unwrap();
    let old = owner.compare(request(&f), 42).await.unwrap();
    let reader = owner
        .cache
        .acquire(&old.snapshot.repo, Source::Github)
        .await
        .unwrap();
    f.state.id.store(43, SeqCst);
    let contender = Service::new_shared(config.clone(), f.github())
        .await
        .unwrap();
    let peer = Service::new_shared(config, f.github()).await.unwrap();
    for service in [&contender, &peer] {
        let error = service.compare(request(&f), 43).await.unwrap_err();
        assert_eq!(error.code, "preparing", "{error:?}");
        assert!(!root.join(".failures/43.json").exists());
    }
    drop(reader);
    let ready = contender.compare(request(&f), 43).await.unwrap();
    assert_eq!(ready.snapshot.repo.id, 43);
    assert!(root.join("43").is_dir());
    assert!(!root.join("42").exists());
}

/// Fetch bytes alone fit: only the completed stage, including binding and refs, is too big.
#[tokio::test]
async fn cold_clone_metadata_must_fit_before_publication() {
    let f = Fixture::new().await;
    let reference = Service::new_shared(f.config("metadata-reference"), f.github())
        .await
        .unwrap();
    reference.compare(request(&f), 42).await.unwrap();
    let complete = root_bytes(&reference.cache.config().cache_root.join("42")).await;
    let mut config = f.config("metadata-rejected");
    config.limits.max_repo_bytes = complete - 1;
    let root = config.cache_root.clone();
    let service = Service::new_shared(config, f.github()).await.unwrap();
    let error = service.compare(request(&f), 42).await.unwrap_err();
    assert_eq!(error.message, "repository disk limit exceeded");
    assert!(
        !root.join("42").exists(),
        "oversized completed stage was published"
    );
    assert_eq!(service.git.metrics.fetches.load(SeqCst), 1);
}

/// An inventory-generation digit added after the transfer also counts against quota.
#[tokio::test]
async fn warm_refresh_metadata_must_fit_before_publication() {
    let f = Fixture::new().await;
    let config = f.config("refresh-metadata");
    let (_, old) = populate_shared(&f, &config).await;
    let live = config.cache_root.join("42");
    let binding = live.join("harnx-review-binding.json");
    let mut value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&binding).unwrap()).unwrap();
    value["inventory_generation"] = 9.into();
    std::fs::write(&binding, serde_json::to_vec(&value).unwrap()).unwrap();
    let mut config = config;
    config.limits.max_repo_bytes = root_bytes(&live).await;
    let service = Service::new_shared(config, f.github()).await.unwrap();
    git(
        &f.remote,
        &["update-ref", "refs/heads/metadata-only", &f.feature],
    )
    .await;
    let reader = service
        .cache
        .acquire(&old.snapshot.repo, Source::Github)
        .await
        .unwrap();
    let before = git(
        &live,
        &["for-each-ref", "--format=%(objectname) %(refname)"],
    )
    .await;
    let rejected = tokio::spawn(forced_refresh(service.clone(), old.snapshot.repo));
    wait_for_condemnation(&live).await;
    assert_eq!(
        git(
            &live,
            &["for-each-ref", "--format=%(objectname) %(refname)"]
        )
        .await,
        before,
        "metadata-rejected tracking refs must never become visible"
    );
    let after: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&binding).unwrap()).unwrap();
    assert_eq!(
        after, value,
        "rejected inventory must not advance the binding"
    );
    drop(reader);
    let error = rejected.await.unwrap().unwrap_err();
    assert_eq!(error.message, "repository disk limit exceeded");
    assert_eq!(service.git.metrics.fetches.load(SeqCst), 1);
    assert!(!live.exists());
}

/// Publishing an already-present, uncertified pin grows refs even when no fetch is needed.
#[tokio::test]
async fn warm_pin_metadata_must_fit_before_publication() {
    let f = Fixture::new().await;
    let config = f.config("pin-metadata");
    let (reference, old) = populate_shared(&f, &config).await;
    let live = config.cache_root.join("42");
    let oid = import_unpublished_pin(&f, &live).await;
    assert!(!reference
        .cache
        .commit_ready(&live, false, &oid)
        .await
        .unwrap());
    let mut config = config;
    config.limits.max_repo_bytes = root_bytes(&live).await;
    let service = Service::new_shared(config, f.github()).await.unwrap();
    let reader = service
        .cache
        .acquire(&old.snapshot.repo, Source::Github)
        .await
        .unwrap();
    let rejected = {
        let service = service.clone();
        let oid = oid.clone();
        tokio::spawn(async move {
            let writer = service.cache.elect(42).await.unwrap();
            service
                .cache
                .fetch_commit(&writer, &old.snapshot.repo, &oid)
                .await
        })
    };
    wait_for_condemnation(&live).await;
    assert!(
        !service
            .cache
            .commit_ready(&live, false, &oid)
            .await
            .unwrap(),
        "metadata-rejected proof must never become readable"
    );
    assert!(!live
        .join(format!("refs/harnx-review/published/{oid}"))
        .exists());
    drop(reader);
    let error = rejected.await.unwrap().unwrap_err();
    assert_eq!(error.message, "repository disk limit exceeded");
    assert_eq!(service.git.metrics.fetches.load(SeqCst), 0);
    assert!(!live.exists());
}

async fn wait_for_condemnation(live: &Path) {
    let marker = live.parent().unwrap().join(".failures/42.condemned");
    tokio::time::timeout(Duration::from_secs(30), async {
        while !marker.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("metadata growth must be condemned while existing reader keeps refs inspectable");
    assert!(live.is_dir(), "deletion must wait for reader");
}

/// A no-transfer proof needs only its ref bytes, not a full max-repo reservation.
#[tokio::test]
async fn metadata_only_pin_fits_without_evicting_busy_peer() {
    let f = Fixture::new().await;
    let config = f.config("pin-delta");
    let reference = Service::new_shared(config.clone(), f.github())
        .await
        .unwrap();
    let old = reference.compare(request(&f), 42).await.unwrap();
    f.state.id.store(43, SeqCst);
    let peer_repo = reference
        .compare(request(&f), 43)
        .await
        .unwrap()
        .snapshot
        .repo;
    f.state.id.store(42, SeqCst);
    let live = config.cache_root.join("42");
    let oid = import_unpublished_pin(&f, &live).await;
    let current = root_bytes(&live).await;
    let peer_bytes = root_bytes(&config.cache_root.join("43")).await;
    let mut config = config;
    config.limits.max_cache_bytes = current + peer_bytes + 41;
    config.limits.max_repo_bytes = config.limits.max_cache_bytes;
    let service = Service::new_shared(config, f.github()).await.unwrap();
    let reader = service
        .cache
        .acquire(&peer_repo, Source::Github)
        .await
        .unwrap();
    let writer = service.cache.elect(42).await.unwrap();
    service
        .cache
        .fetch_commit(&writer, &old.snapshot.repo, &oid)
        .await
        .unwrap();
    assert!(service
        .cache
        .commit_ready(&live, false, &oid)
        .await
        .unwrap());
    assert_eq!(root_bytes(&live).await, current + 41);
    assert_eq!(root_bytes(&reader.path).await, peer_bytes);
    assert_eq!(service.git.metrics.fetches.load(SeqCst), 0);
}

async fn import_unpublished_pin(f: &Fixture, live: &Path) -> String {
    let oid = super::fixtures::advance_feature(f).await;
    git(
        live,
        &[
            "fetch",
            "--no-tags",
            "--no-write-fetch-head",
            f.remote.to_str().unwrap(),
            &oid,
        ],
    )
    .await;
    oid
}

async fn populate_shared(
    f: &Fixture,
    config: &ServiceConfig,
) -> (std::sync::Arc<Service>, harnx_review::model::Comparison) {
    let service = Service::new_shared(config.clone(), f.github())
        .await
        .unwrap();
    let comparison = service.compare(request(f), 42).await.unwrap();
    (service, comparison)
}

/// Packed refs need loose replacements, and an existing reflog appends even when
/// automatic reflog creation is disabled. Both must fit before changing tracking refs.
#[tokio::test]
async fn warm_reflog_growth_must_fit_before_publication() {
    let f = Fixture::new().await;
    let mut config = f.config("reflog-metadata");
    let (_, old) = populate_shared(&f, &config).await;
    let live = config.cache_root.join("42");
    git(&live, &["pack-refs", "--all"]).await;
    git(&live, &["config", "core.logAllRefUpdates", "always"]).await;
    let log = live.join("logs/refs/remotes/origin/main");
    tokio::fs::create_dir_all(log.parent().unwrap())
        .await
        .unwrap();
    tokio::fs::write(&log, b"").await.unwrap();
    let before = root_bytes(&live).await;
    let previous = git(&live, &["rev-parse", "refs/remotes/origin/main"]).await;
    assert_ne!(previous, f.feature);
    // Four existing refs can each acquire a 41-byte loose replacement. The log's
    // append is the only remaining growth that can push publication over this cap.
    config.limits.max_repo_bytes = before + 4 * 41;
    let service = Service::new_shared(config, f.github()).await.unwrap();
    let reader = service
        .cache
        .acquire(&old.snapshot.repo, Source::Github)
        .await
        .unwrap();
    git(&f.remote, &["update-ref", "refs/heads/main", &f.feature]).await;
    let rejected = tokio::spawn(forced_refresh(service.clone(), old.snapshot.repo));
    wait_for_condemnation(&live).await;
    assert_eq!(
        git(&live, &["rev-parse", "refs/remotes/origin/main"]).await,
        previous,
        "reflog-rejected tracking ref must never become visible"
    );
    assert!(tokio::fs::read(&log).await.unwrap().is_empty());
    drop(reader);
    assert_eq!(
        rejected.await.unwrap().unwrap_err().message,
        "repository disk limit exceeded"
    );
    assert!(!live.exists());
}

async fn forced_refresh(
    service: std::sync::Arc<Service>,
    repo: harnx_review::model::Repository,
) -> harnx_review::error::Result<()> {
    let writer = service.cache.elect(repo.id).await.unwrap();
    service
        .cache
        .refresh_repository(&writer, &repo, true, None)
        .await
}
