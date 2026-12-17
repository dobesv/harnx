// SPDX-License-Identifier: MIT OR Apache-2.0

//! Shared-cache races that need a writer stopped at a precise point: inside its ref
//! publication, or between two workers' refreshes. Writers run in separate worker processes
//! (see `shared_cache::Worker`).

use super::fixtures::{advance_feature, file, git, Fixture};
use super::shared_cache::{bounded, finish, outcome, repository, request, shared, Gate, Worker};
use harnx_review::{model::Source, Service};
use std::{
    path::Path,
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

fn binding(root: &Path) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(root.join("42/harnx-review-binding.json")).unwrap())
        .unwrap()
}

/// A reader that finds a branch missing while another process is between announcing and
/// finishing a publication waits for that publication instead of reporting the branch gone.
#[tokio::test(flavor = "multi_thread")]
async fn shared_cache_reader_joins_a_live_publication_for_a_new_branch() {
    let f = Fixture::new().await;
    let root = f.root.path().join("shared");
    shared(&f, &root)
        .await
        .compare(request(), 42)
        .await
        .unwrap();
    let advanced = advance_feature(&f).await;
    git(
        &f.remote,
        &["update-ref", "refs/heads/feature/new", &advanced],
    )
    .await;
    let gate = Gate::new(f.root.path());
    gate.arm();
    let writer = Worker::new(&f, &root).eager().gated(&gate).spawn();
    gate.reached().await;
    assert_eq!(binding(&root)["publishing"], true);
    let reader = shared(&f, &root).await;
    let mut handle = reader
        .cache
        .acquire(&repository(), Source::Github)
        .await
        .unwrap();
    let probe = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(root.join(".locks/42.read.lock"))
        .unwrap();
    assert!(matches!(
        probe.try_lock(),
        Err(std::fs::TryLockError::WouldBlock)
    ));
    let mut task = {
        let reader = reader.clone();
        tokio::spawn(async move {
            reader
                .cache
                .branch_tip(&mut handle, &repository(), "feature/new")
                .await
        })
    };
    // Only branch_tip's publishing path can give up this live handle's read lease.
    // Observe that handoff while the writer is still gated, not merely a pending task.
    tokio::select! {
        result = &mut task => panic!("reader finished before publication: {result:?}"),
        result = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match probe.try_lock() {
                    Ok(()) => break,
                    Err(std::fs::TryLockError::WouldBlock) => (),
                    Err(error) => panic!("reader handoff probe failed: {error}"),
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }) => result.expect("reader never observed the publishing binding"),
    }
    drop(probe);
    assert_eq!(binding(&root)["publishing"], true);
    gate.release();
    assert_eq!(task.await.unwrap().unwrap(), advanced);
    assert_eq!(reader.git.metrics.fetches.load(Ordering::SeqCst), 0);
    assert_eq!(finish(writer).await, 1);
}

/// A tracking ref that points at a commit no publication rooted (as during the gap between
/// moving tracking refs and recording the proof roots) is never served: the reader joins a
/// refresh and gets the published tip.
#[tokio::test(flavor = "multi_thread")]
async fn shared_cache_unpublished_tracking_oid_joins_a_refresh() {
    let f = Fixture::new().await;
    let root = f.root.path().join("shared");
    let service = shared(&f, &root).await;
    service.compare(request(), 42).await.unwrap();
    let clone = root.join("42");
    let tree = format!("{}^{{tree}}", f.feature);
    let stray = git(
        &clone,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "commit-tree",
            &tree,
            "-p",
            &f.feature,
            "-m",
            "stray",
        ],
    )
    .await;
    git(
        &clone,
        &["update-ref", "refs/remotes/origin/feature/name", &stray],
    )
    .await;
    let fetches = service.git.metrics.fetches.load(Ordering::SeqCst);
    let mut handle = service
        .cache
        .acquire(&repository(), Source::Github)
        .await
        .unwrap();
    let tip = service
        .cache
        .branch_tip(&mut handle, &repository(), "feature/name")
        .await
        .unwrap();
    assert_eq!(tip, f.feature, "served an unpublished tracking oid");
    assert_eq!(
        service.git.metrics.fetches.load(Ordering::SeqCst),
        fetches + 1
    );
}

/// A writer SIGKILLed inside its ref publication leaves `publishing` set; once its git is
/// gone the next request repairs the publication and serves the new head.
#[tokio::test(flavor = "multi_thread")]
async fn shared_cache_writer_killed_mid_publication_recovers() {
    let f = Fixture::new().await;
    let root = f.root.path().join("shared");
    let service = shared(&f, &root).await;
    service.compare(request(), 42).await.unwrap();
    let advanced = advance_feature(&f).await;
    let gate = Gate::new(f.root.path());
    gate.arm();
    let mut writer = Worker::new(&f, &root).eager().gated(&gate).spawn();
    gate.reached().await;
    writer.kill().unwrap();
    writer.wait().unwrap();
    // The paused git still holds the write lock; let it fail without moving any ref.
    gate.abort();
    let start = Instant::now();
    while service.cache.try_elect(42).unwrap().is_none() {
        assert!(start.elapsed() < Duration::from_secs(60));
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(binding(&root)["publishing"], true);
    let reader = shared(&f, &root).await;
    let current = reader.compare(request(), 42).await.unwrap();
    assert_eq!(current.snapshot.head_sha, advanced);
    assert_eq!(binding(&root)["publishing"], false);
}

/// An exact commit certified before a restart is served after it without another fetch,
/// even though no branch points at it any more.
#[tokio::test(flavor = "multi_thread")]
async fn shared_cache_restart_keeps_a_certified_pin() {
    let f = Fixture::new().await;
    let root = f.root.path().join("shared");
    let old = f.feature.clone();
    let merge_base = git(&f.checkout, &["merge-base", &f.base, &old]).await;
    // Force-push a replacement so no branch reaches the old head.
    git(&f.checkout, &["reset", "--hard", &f.base]).await;
    git(&f.checkout, &["commit", "--allow-empty", "-m", "replace"]).await;
    f.push().await;
    assert_eq!(finish(Worker::new(&f, &root).spawn()).await, 1);
    let pinned = || Worker::new(&f, &root).pinned(&f.base, &old, &merge_base);
    let proofs = |from: usize| {
        let commit = format!("/commits/{old}");
        f.state.requests.lock().unwrap()[from..]
            .iter()
            .filter(|(path, _)| path.ends_with(&commit))
            .count()
    };
    let seen = f.state.requests.lock().unwrap().len();
    let first = outcome(pinned().spawn()).await;
    assert_eq!(first["head"], old.as_str(), "{first}");
    assert_eq!(first["fetches"], 1, "{first}");
    let certified = proofs(seen);
    let calls = f.state.git_calls.load(Ordering::SeqCst);
    let seen = f.state.requests.lock().unwrap().len();
    let again = outcome(pinned().spawn()).await;
    assert_eq!(again["head"], old.as_str(), "{again}");
    assert_eq!(again["fetches"], 0, "{again}");
    assert_eq!(f.state.git_calls.load(Ordering::SeqCst), calls);
    // Authorizing the request still looks the head up, but the pin is served from its
    // certification: a present yet uncertified commit would be proven with GitHub again.
    assert_eq!(proofs(seen), certified - 1);
}

/// After one worker's refresh shows a branch is gone, another worker trusts that inventory:
/// `ref_unavailable` without a fetch of its own.
#[tokio::test(flavor = "multi_thread")]
async fn shared_cache_second_worker_sees_a_completed_refresh_missing_branch() {
    let f = Fixture::new().await;
    let root = f.root.path().join("shared");
    assert_eq!(finish(Worker::new(&f, &root).spawn()).await, 1);
    git(&f.remote, &["update-ref", "-d", "refs/heads/feature/name"]).await;
    let first = outcome(Worker::new(&f, &root).eager().spawn()).await;
    assert_eq!(first["error"], "ref_unavailable", "{first}");
    let calls = f.state.git_calls.load(Ordering::SeqCst);
    let second = outcome(Worker::new(&f, &root).spawn()).await;
    assert_eq!(second["error"], "ref_unavailable", "{second}");
    assert_eq!(second["fetches"], 0, "{second}");
    assert_eq!(f.state.git_calls.load(Ordering::SeqCst), calls);
}

/// A read lease held across another process's warm fetch neither blocks the fetch nor
/// breaks: the old snapshot stays readable and the next request sees the new head.
#[tokio::test(flavor = "multi_thread")]
async fn shared_cache_read_held_across_a_completing_warm_fetch() {
    let f = Fixture::new().await;
    let root = f.root.path().join("shared");
    let service = shared(&f, &root).await;
    let old = service.compare(request(), 42).await.unwrap();
    let advanced = advance_feature(&f).await;
    let (held, _) = service.verified_snapshot(&old.snapshot, 42).await.unwrap();
    let mut writer = Worker::new(&f, &root).eager().spawn();
    let start = Instant::now();
    while writer.try_wait().unwrap().is_none() {
        if start.elapsed() > Duration::from_secs(60) {
            writer.kill().unwrap();
            panic!("the warm fetch waited for a reader");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(finish(writer).await, 1);
    let content = service.file(file(&old, "edit.txt"), 42).await.unwrap();
    assert!(content.new_content.unwrap().contains("changed"));
    drop(held);
    let current = service.compare(request(), 42).await.unwrap();
    assert_eq!(current.snapshot.head_sha, advanced);
}

/// A fetch whose pack lands whole and pushes the clone past its cap, and whose transfer
/// then fails, still condemns the clone instead of reporting a plain git failure.
#[tokio::test(flavor = "multi_thread")]
async fn shared_cache_transport_error_after_oversize_install_condemns_the_clone() {
    let f = Fixture::new().await;
    let root = f.root.path().join("shared");
    let mut config = bounded(&root);
    config.limits.fetch_interval = Duration::ZERO;
    let service = Service::new_shared(config, f.github()).await.unwrap();
    service.compare(request(), 42).await.unwrap();
    super::cache_quota::push_growth(&f).await;
    f.state.truncate_fetch.store(true, Ordering::SeqCst);
    let error = service.compare(request(), 42).await.unwrap_err();
    assert_eq!(error.code, "resource_limit", "{error:?}");
    assert!(!root.join("42").exists(), "the oversized clone survived");
    assert!(!root.join(".failures/42.condemned").exists());
}

fn limited(f: &Fixture, root: &Path) -> impl std::future::Future<Output = std::sync::Arc<Service>> {
    let mut config = super::fixtures::fixture_config(root.to_path_buf());
    config.limits.max_repositories = 2;
    let github = f.github();
    async move { Service::new_shared(config, github).await.unwrap() }
}

fn other(id: u64) -> harnx_review::model::Repository {
    harnx_review::model::Repository { id, ..repository() }
}

fn published(root: &Path) -> Vec<u64> {
    let mut ids: Vec<u64> = std::fs::read_dir(root)
        .unwrap()
        .filter_map(|entry| {
            entry
                .unwrap()
                .file_name()
                .into_string()
                .unwrap()
                .parse()
                .ok()
        })
        .collect();
    ids.sort_unstable();
    ids
}

fn finished_stage(root: &Path, id: u64) -> bool {
    std::fs::read_dir(root).unwrap().any(|entry| {
        let entry = entry.unwrap();
        let name = entry.file_name().into_string().unwrap();
        name.starts_with(&format!(".clone-{id}-"))
            && entry.path().join("harnx-review-binding.json").exists()
    })
}

/// Two cold clones of different repositories race for the last repository slot. The first
/// one's finished stage holds no slot until it is renamed into place, so it keeps the
/// maintenance lock through publication: the second clone's admission sees the published
/// repository and can't take a slot that is already spoken for.
#[tokio::test(flavor = "multi_thread")]
async fn shared_cache_cold_clones_never_exceed_the_repository_cap() {
    let f = Fixture::new().await;
    let root = f.root.path().join("shared");
    let active = limited(&f, &root).await;
    active.compare(request(), 42).await.unwrap();
    // Repository 42 stays in use, so admission can't evict it.
    let _reading = active
        .cache
        .acquire(&repository(), Source::Github)
        .await
        .unwrap();
    // Stop the first clone just before its rename: publication needs this lock exclusively.
    let readers = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join(".locks/43.read.lock"))
        .unwrap();
    readers.lock_shared().unwrap();
    // The mock GitHub answers for one repository id at a time.
    f.state.id.store(43, Ordering::SeqCst);
    let first = {
        let service = limited(&f, &root).await;
        tokio::spawn(async move {
            let lease = service.cache.elect(43).await?;
            service.cache.clone_repository(&lease, &other(43)).await
        })
    };
    let start = Instant::now();
    while !finished_stage(&root, 43) {
        if first.is_finished() {
            panic!("first clone ended early: {:?}", first.await.unwrap());
        }
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "stage never finished"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let published_at = Instant::now();
    f.state.id.store(44, Ordering::SeqCst);
    let inventories = f.state.requests.lock().unwrap().len();
    let second = {
        let service = limited(&f, &root).await;
        tokio::spawn(async move {
            let lease = service.cache.elect(44).await?;
            service.cache.clone_repository(&lease, &other(44)).await
        })
    };
    // The second clone asks GitHub for its inventory, then for the maintenance lock. The
    // waiting publication still holds maintenance, so no quota scan sees its stage mid-rename
    // and the second clone can't admit itself yet.
    while f.state.requests.lock().unwrap().len() == inventories && !second.is_finished() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    // The first clone gives up after its 10 s publish wait; stay well inside it.
    assert!(
        published_at.elapsed() < Duration::from_secs(8),
        "too slow to judge the race: {:?}",
        published_at.elapsed()
    );
    let maintenance = std::fs::File::open(root.join(".maintenance.lock")).unwrap();
    let maintenance_held = match maintenance.try_lock() {
        Ok(()) => false,
        Err(std::fs::TryLockError::WouldBlock) => true,
        Err(error) => panic!("maintenance probe failed: {error}"),
    };
    drop(maintenance);
    let second_waited = !second.is_finished();
    readers.unlock().unwrap();
    let first = first.await.unwrap();
    let second = second.await.unwrap();
    assert!(
        first.is_ok() && second.is_ok()
            || second
                .as_ref()
                .is_err_and(|error| error.code == "resource_limit"),
        "{first:?} {second:?}"
    );
    let ids = published(&root);
    assert!(
        ids.len() <= 2,
        "published {ids:?} with max_repositories = 2"
    );
    assert!(ids.contains(&42), "{ids:?}");
    assert!(maintenance_held, "maintenance released before publication");
    assert!(
        second_waited,
        "second clone admitted before the first published"
    );
}

/// A later pin's writer handoff can reopen a different clone. Earlier pins must be checked
/// again under the final read lease rather than trusted from the discarded clone.
#[tokio::test(flavor = "multi_thread")]
async fn shared_cache_pin_handoff_revalidates_the_entire_set_after_replacement() {
    let f = Fixture::new().await;
    let root = f.root.path().join("shared");
    let service = shared(&f, &root).await;
    service.compare(request(), 42).await.unwrap();
    super::shared_cache::writer_gone(&service, Duration::from_secs(30)).await;
    let mut handle = service
        .cache
        .acquire(&repository(), Source::Github)
        .await
        .unwrap();
    assert!(service
        .cache
        .commit_ready(&handle.path, false, &f.feature)
        .await
        .unwrap());

    // Make a replacement whose heads contain B but not the old feature pin A.
    git(&f.checkout, &["checkout", "main"]).await;
    tokio::fs::write(f.checkout.join("replacement.txt"), b"replacement")
        .await
        .unwrap();
    git(&f.checkout, &["add", "."]).await;
    git(&f.checkout, &["commit", "-m", "replacement pin"]).await;
    let later = git(&f.checkout, &["rev-parse", "HEAD"]).await;
    f.push().await;
    git(
        &f.remote,
        &["update-ref", "refs/heads/feature/name", &f.base],
    )
    .await;
    let replacement_root = f.root.path().join("replacement");
    let replacement = shared(&f, &replacement_root).await;
    replacement.compare(request(), 42).await.unwrap();
    super::shared_cache::writer_gone(&replacement, Duration::from_secs(30)).await;
    assert!(!replacement
        .cache
        .commit_ready(&replacement_root.join("42"), false, &f.feature)
        .await
        .unwrap());

    // Queue the later pin behind our writer and wait for the reader's actual lease handoff.
    let writer = service.cache.elect(42).await.unwrap();
    let checking = {
        let service = service.clone();
        let earlier = f.feature.clone();
        let later = later.clone();
        let base = f.base.clone();
        tokio::spawn(async move {
            service
                .cache
                .ensure_commits(&mut handle, &repository(), &[&earlier, &later, &base])
                .await
                .unwrap();
            handle
        })
    };
    let exclusive = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(root.join(".locks/42.read.lock"))
        .unwrap();
    tokio::time::timeout(Duration::from_secs(30), async {
        while exclusive.try_lock().is_err() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    std::fs::remove_dir_all(root.join("42")).unwrap();
    std::fs::rename(replacement_root.join("42"), root.join("42")).unwrap();
    drop(exclusive);
    drop(writer);
    let handle = tokio::time::timeout(Duration::from_secs(30), checking)
        .await
        .unwrap()
        .unwrap();
    for id in [&f.feature, &later, &f.base] {
        assert!(
            service
                .cache
                .commit_ready(&handle.path, false, id)
                .await
                .unwrap(),
            "lost pin {id} after replacement"
        );
    }
}
