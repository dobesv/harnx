// SPDX-License-Identifier: MIT OR Apache-2.0

//! Detached writer jobs: requests wait at most `prepare_wait` for a clone or fetch, answer
//! `preparing` after that, and never cancel the git work by going away.

use super::fixtures::{advance_feature, fixture_config, git, request, Fixture};
use harnx_review::{
    cache::RepoState,
    config::{Limits, ServiceConfig},
    error::Error,
    model::CompareRequest,
    Service,
};
use std::{
    future::Future,
    path::Path,
    sync::{atomic::Ordering, Arc},
    time::{Duration, Instant},
};

const SHORT: Duration = Duration::from_millis(300);
/// How long a `preparing` answer may take: `prepare_wait` plus scheduling slack.
const PROMPT: Duration = Duration::from_secs(5);
const BOUND: Duration = Duration::from_secs(60);

fn config(root: &Path, tweak: impl FnOnce(&mut Limits)) -> ServiceConfig {
    let mut config = fixture_config(root.to_path_buf());
    tweak(&mut config.limits);
    config
}

async fn service(f: &Fixture, name: &str, tweak: impl FnOnce(&mut Limits)) -> Arc<Service> {
    Service::new_shared(config(&f.root.path().join(name), tweak), f.github())
        .await
        .unwrap()
}

fn short(limits: &mut Limits) {
    limits.prepare_wait = SHORT;
}

/// Holds every git HTTP request at the fixture server until `release`.
fn hold(f: &Fixture) -> impl Future<Output = ()> + '_ {
    f.state.hold_git.store(true, Ordering::SeqCst);
    f.state.entered_git.notified()
}

fn release(f: &Fixture) {
    f.state.hold_git.store(false, Ordering::SeqCst);
    f.state.release_git.notify_waiters();
}

fn fetches(service: &Service) -> u64 {
    service.git.metrics.fetches.load(Ordering::SeqCst)
}

fn assert_preparing(result: Result<impl std::fmt::Debug, Error>) {
    let error = result.unwrap_err();
    assert_eq!(error.code, "preparing", "{error:?}");
    assert_eq!(error.status, 503);
    assert_eq!(error.message, "cloning repository; retry shortly");
    assert_eq!(error.retry_after_seconds, Some(2));
}

/// Runs `call` and checks it answered within `PROMPT`.
async fn prompt<T>(call: impl Future<Output = T>) -> T {
    let start = Instant::now();
    let value = call.await;
    assert!(start.elapsed() < PROMPT, "took {:?}", start.elapsed());
    value
}

async fn until_ready(service: &Service, id: u64) {
    let start = Instant::now();
    while service.cache.probe(id).await.unwrap() != RepoState::Ready {
        assert!(
            start.elapsed() < BOUND,
            "repository {id} never became ready"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Retries `compare` the way a client honouring `Retry-After` would, faster.
async fn compare_until_ready(service: &Service, request: CompareRequest, id: u64) {
    let start = Instant::now();
    loop {
        match service.compare(request.clone(), id).await {
            Ok(_) => return,
            Err(error) if error.code == "preparing" => {
                assert!(start.elapsed() < BOUND, "still preparing");
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(error) => panic!("{error:?}"),
        }
    }
}

async fn pinned(f: &Fixture, head: &str) -> CompareRequest {
    let merge_base = git(&f.checkout, &["merge-base", &f.base, head]).await;
    CompareRequest {
        base: Some(f.base.clone()),
        head: head.into(),
        merge_base_sha: Some(merge_base),
        repo_id: Some(42),
        ..request(f)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn preparing_cold_clone_answers_promptly_until_the_clone_lands() {
    let f = Fixture::new().await;
    let service = service(&f, "cold", short).await;
    let entered = hold(&f);
    assert_preparing(prompt(service.compare(request(&f), 42)).await);
    entered.await;
    // A retry joins the same job instead of starting another.
    assert_preparing(prompt(service.compare(request(&f), 42)).await);
    assert_eq!(
        service.cache.probe(42).await.unwrap(),
        RepoState::WriterRunning
    );
    release(&f);
    compare_until_ready(&service, request(&f), 42).await;
    assert_eq!(fetches(&service), 1);
}

/// The request that started a cold clone going away doesn't cancel it.
#[tokio::test(flavor = "multi_thread")]
async fn preparing_dropped_request_keeps_the_cold_clone_running() {
    let f = Fixture::new().await;
    // Default fixture wait: the request would block for the whole clone.
    let service = service(&f, "cancel-cold", |_| ()).await;
    let entered = hold(&f);
    let task = spawn_compare(&service, request(&f));
    entered.await;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    release(&f);
    until_ready(&service, 42).await;
    let calls = f.state.git_calls.load(Ordering::SeqCst);
    service.compare(request(&f), 42).await.unwrap();
    assert_eq!(f.state.git_calls.load(Ordering::SeqCst), calls);
    assert_eq!(fetches(&service), 1);
}

/// Same for a warm fetch of a missing commit.
#[tokio::test(flavor = "multi_thread")]
async fn preparing_dropped_request_keeps_the_warm_fetch_running() {
    let f = Fixture::new().await;
    let service = service(&f, "cancel-warm", |_| ()).await;
    service.compare(request(&f), 42).await.unwrap();
    let advanced = advance_feature(&f).await;
    let pin = pinned(&f, &advanced).await;
    let entered = hold(&f);
    let task = {
        let service = service.clone();
        let pin = pin.clone();
        tokio::spawn(async move { service.compare(pin, 42).await })
    };
    entered.await;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    release(&f);
    let start = Instant::now();
    // The job holds the write lock until it finishes.
    while fetches(&service) < 2 || service.cache.try_elect(42).unwrap().is_none() {
        assert!(start.elapsed() < BOUND, "the fetch didn't finish");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let calls = f.state.git_calls.load(Ordering::SeqCst);
    let comparison = service.compare(pin, 42).await.unwrap();
    assert_eq!(comparison.snapshot.head_sha, advanced);
    assert_eq!(f.state.git_calls.load(Ordering::SeqCst), calls);
}

/// A small fetch for a missing commit finishes inside `prepare_wait`: one request, no 503.
#[tokio::test(flavor = "multi_thread")]
async fn preparing_small_warm_fetch_succeeds_in_one_request() {
    let f = Fixture::new().await;
    let service = service(&f, "warm", |limits| {
        limits.prepare_wait = Duration::from_secs(30);
    })
    .await;
    service.compare(request(&f), 42).await.unwrap();
    let advanced = advance_feature(&f).await;
    let comparison = service
        .compare(pinned(&f, &advanced).await, 42)
        .await
        .unwrap();
    assert_eq!(comparison.snapshot.head_sha, advanced);
    assert_eq!(fetches(&service), 2);
}

/// A due head refresh that is slow doesn't hold up the page: the request that started it
/// serves the published tip after `prepare_wait`.
#[tokio::test(flavor = "multi_thread")]
async fn preparing_slow_refresh_serves_the_current_tip() {
    let f = Fixture::new().await;
    let service = service(&f, "fresh", |limits| {
        limits.prepare_wait = SHORT;
        limits.fetch_interval = Duration::from_millis(1);
    })
    .await;
    compare_until_ready(&service, request(&f), 42).await;
    settle_refreshes(&service).await;
    advance_feature(&f).await;
    let before = fetches(&service);
    let entered = hold(&f);
    let comparison = prompt(service.compare(request(&f), 42)).await.unwrap();
    assert_eq!(comparison.snapshot.head_sha, f.feature);
    entered.await;
    assert_eq!(fetches(&service), before + 1);
    release(&f);
}

/// Requests that find a slow refresh already running don't wait for it at all, and pinned
/// commits already present are served meanwhile. `prepare_wait` is long here, so the
/// starter is still waiting when they answer: that order, not their latency, is the check.
#[tokio::test(flavor = "multi_thread")]
async fn preparing_slow_refresh_does_not_hold_up_later_requests() {
    let f = Fixture::new().await;
    let service = service(&f, "joiners", |limits| {
        limits.prepare_wait = BOUND;
        limits.fetch_interval = Duration::from_millis(1);
    })
    .await;
    service.compare(request(&f), 42).await.unwrap();
    settle_refreshes(&service).await;
    let advanced = advance_feature(&f).await;
    let before = fetches(&service);
    let entered = hold(&f);
    let starter = spawn_compare(&service, request(&f));
    entered.await;
    let again = prompt(service.compare(request(&f), 42)).await.unwrap();
    assert_eq!(again.snapshot.head_sha, f.feature);
    let present = pinned(&f, &f.feature).await;
    prompt(service.compare(present, 42)).await.unwrap();
    assert!(
        !starter.is_finished(),
        "the refresh finished while git was held"
    );
    assert_eq!(fetches(&service), before + 1);
    release(&f);
    let refreshed = starter.await.unwrap().unwrap();
    assert_eq!(refreshed.snapshot.head_sha, advanced);
}

/// Runs `compare` for repository 42 as a task the test can abort or check on.
fn spawn_compare(
    service: &Arc<Service>,
    request: CompareRequest,
) -> tokio::task::JoinHandle<Result<harnx_review::model::Comparison, Error>> {
    let service = service.clone();
    tokio::spawn(async move { service.compare(request, 42).await })
}

/// Waits until no refresh the setup started is still running, so the next one is the test's.
async fn settle_refreshes(service: &Service) {
    while service.cache.try_elect(42).unwrap().is_none() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// A clone too large for the disk limit records its error for every process on the root:
/// another worker answers it without electing or touching git until the backoff ends, and a
/// later successful clone removes the record.
#[tokio::test(flavor = "multi_thread")]
async fn preparing_failed_clone_is_shared_and_backed_off() {
    let f = Fixture::new().await;
    let root = f.root.path().join("failed");
    let oversize = |limits: &mut Limits| {
        limits.max_repo_bytes = 100;
        limits.max_cache_bytes = 100;
        limits.failure_backoff = Duration::from_secs(600);
    };
    let first = Service::new_shared(config(&root, oversize), f.github())
        .await
        .unwrap();
    let error = first.compare(request(&f), 42).await.unwrap_err();
    assert_eq!(error.code, "resource_limit");
    let record = root.join(".failures/42.json");
    assert!(record.exists());
    let second = Service::new_shared(config(&root, oversize), f.github())
        .await
        .unwrap();
    let calls = f.state.git_calls.load(Ordering::SeqCst);
    for service in [&first, &second] {
        let again = service.compare(request(&f), 42).await.unwrap_err();
        assert_eq!((again.code, again.message), (error.code, error.message));
    }
    assert_eq!(f.state.git_calls.load(Ordering::SeqCst), calls);
    // A process whose backoff has ended clones again; success clears the record.
    let later = Service::new_shared(
        config(&root, |limits| {
            limits.failure_backoff = Duration::from_secs(1)
        }),
        f.github(),
    )
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(2100)).await;
    later.compare(request(&f), 42).await.unwrap();
    assert!(!record.exists());
}

/// A pin whose fetch fails is backed off for that pin only: the cached comparison keeps
/// serving, and retrying the pin returns its error without git.
#[tokio::test(flavor = "multi_thread")]
async fn preparing_failed_pin_does_not_poison_the_comparison() {
    let f = Fixture::new().await;
    let service = service(&f, "pin", |limits| {
        limits.failure_backoff = Duration::from_secs(600);
    })
    .await;
    service.compare(request(&f), 42).await.unwrap();
    let advanced = advance_feature(&f).await;
    let pin = pinned(&f, &advanced).await;
    f.state.truncate_fetch.store(true, Ordering::SeqCst);
    let error = service.compare(pin.clone(), 42).await.unwrap_err();
    assert_ne!(error.code, "preparing");
    let calls = f.state.git_calls.load(Ordering::SeqCst);
    let again = service.compare(pin, 42).await.unwrap_err();
    assert_eq!((again.code, again.message), (error.code, error.message));
    assert_eq!(f.state.git_calls.load(Ordering::SeqCst), calls);
    let cached = service
        .compare(pinned(&f, &f.feature).await, 42)
        .await
        .unwrap();
    assert_eq!(cached.snapshot.head_sha, f.feature);
    assert!(!f.root.path().join("pin/.failures/42.json").exists());
}

/// Two pins on one repository: the second waits for its own fetch, not just for the first
/// pin's job to finish.
#[tokio::test(flavor = "multi_thread")]
async fn preparing_second_pin_waits_for_its_own_fetch() {
    let f = Fixture::new().await;
    let service = service(&f, "pins", short).await;
    compare_until_ready(&service, request(&f), 42).await;
    let first = advance_feature(&f).await;
    let first_pin = pinned(&f, &first).await;
    git(&f.checkout, &["commit", "--allow-empty", "-m", "second"]).await;
    f.push().await;
    let second = git(&f.checkout, &["rev-parse", "HEAD"]).await;
    // Move the branch away so the first fetch can't bring the second commit along.
    git(&f.checkout, &["reset", "--hard", &first]).await;
    let second_ref = format!("{second}:refs/heads/other");
    git(
        &f.checkout,
        &["push", "--force", f.remote.to_str().unwrap(), &second_ref],
    )
    .await;
    f.push().await;
    let second_pin = pinned(&f, &second).await;
    let entered = hold(&f);
    let spawn = |pin: CompareRequest| {
        let service = service.clone();
        tokio::spawn(async move { service.compare(pin, 42).await })
    };
    let one = spawn(first_pin.clone());
    entered.await;
    // A preparing response while the first transfer is held proves the second pin
    // reached writer admission. A sleep could let both jobs run serially unnoticed.
    let contended = tokio::time::timeout(PROMPT, service.compare(second_pin.clone(), 42))
        .await
        .expect("second pin did not respect prepare_wait");
    assert_preparing(contended);
    assert_eq!(fetches(&service), 2, "second pin bypassed the held writer");
    release(&f);
    match one.await.unwrap() {
        Ok(comparison) => assert_eq!(comparison.snapshot.head_sha, first),
        Err(error) => assert_preparing(Err::<(), _>(error)),
    }
    compare_until_ready(&service, first_pin, 42).await;
    compare_until_ready(&service, second_pin.clone(), 42).await;
    assert_eq!(
        service
            .compare(second_pin, 42)
            .await
            .unwrap()
            .snapshot
            .head_sha,
        second
    );
    assert_eq!(fetches(&service), 3);
}

/// One repository's cold clone doesn't hold up a ready one.
#[tokio::test(flavor = "multi_thread")]
async fn preparing_clone_of_one_repository_leaves_others_serving() {
    let f = Fixture::new().await;
    let service = service(&f, "isolated", short).await;
    // The first clone may outlast `prepare_wait` on a loaded host; retry as a client would.
    compare_until_ready(&service, request(&f), 42).await;
    f.state.id.store(43, Ordering::SeqCst);
    let entered = hold(&f);
    assert_preparing(prompt(service.compare(request(&f), 43)).await);
    entered.await;
    f.state.id.store(42, Ordering::SeqCst);
    prompt(service.compare(request(&f), 42)).await.unwrap();
    release(&f);
}

/// Past the writer-job cap a request that needs a clone gets `preparing` without starting
/// one, and succeeds on a later retry.
#[tokio::test(flavor = "multi_thread")]
async fn preparing_full_writer_admission_answers_preparing() {
    let f = Fixture::new().await;
    let service = service(&f, "admission", |limits| {
        limits.prepare_wait = SHORT;
        limits.writer_jobs = 1;
    })
    .await;
    let entered = hold(&f);
    assert_preparing(prompt(service.compare(request(&f), 42)).await);
    entered.await;
    f.state.id.store(43, Ordering::SeqCst);
    assert_preparing(prompt(service.compare(request(&f), 43)).await);
    assert_eq!(service.cache.probe(43).await.unwrap(), RepoState::Absent);
    f.state.id.store(42, Ordering::SeqCst);
    release(&f);
    compare_until_ready(&service, request(&f), 42).await;
    f.state.id.store(43, Ordering::SeqCst);
    compare_until_ready(&service, request(&f), 43).await;
}

/// A detached managed writer holds its write lease for as long as the git work takes. A
/// local-checkout request for the same repository id must not queue behind it: the lease
/// excludes other writers through the flock, not the in-process checkout mutex.
#[tokio::test(flavor = "multi_thread")]
async fn preparing_managed_writer_does_not_block_local_checkout() {
    let f = Fixture::new().await;
    let mut config = f.local_config("local-writer");
    short(&mut config.limits);
    let service = Service::new(config, f.github()).await.unwrap();
    let lease = service.cache.elect(42).await.unwrap();
    let mut req = request(&f);
    req.source = harnx_review::model::Source::Local;
    req.head = "WORKTREE".into();
    let comparison = tokio::time::timeout(PROMPT, service.compare(req, 42))
        .await
        .expect("local checkout request waited on the managed writer")
        .unwrap();
    assert_eq!(
        comparison.snapshot.source,
        harnx_review::model::Source::Local
    );
    drop(lease);
}

/// A cold clone whose transfer fails with a generic git error is backed off in the process
/// that saw it only: nothing lands in `.failures/`, so another process on the root retries.
#[tokio::test(flavor = "multi_thread")]
async fn preparing_failed_transfer_is_not_shared() {
    let f = Fixture::new().await;
    let root = f.root.path().join("transfer");
    let backoff = |limits: &mut Limits| limits.failure_backoff = Duration::from_secs(600);
    let first = Service::new_shared(config(&root, backoff), f.github())
        .await
        .unwrap();
    f.state.truncate_fetch.store(true, Ordering::SeqCst);
    let error = first.compare(request(&f), 42).await.unwrap_err();
    assert_eq!(error.code, "git_failed", "{error:?}");
    assert!(!root.join(".failures/42.json").exists());
    f.state.truncate_fetch.store(false, Ordering::SeqCst);
    let second = Service::new_shared(config(&root, backoff), f.github())
        .await
        .unwrap();
    let calls = f.state.git_calls.load(Ordering::SeqCst);
    second.compare(request(&f), 42).await.unwrap();
    assert!(f.state.git_calls.load(Ordering::SeqCst) > calls);
}

/// A branch whose tip never shows up as published, however often the clone is refreshed,
/// runs out of attempts with the retryable `preparing`, not a terminal snapshot error.
#[tokio::test(flavor = "multi_thread")]
async fn preparing_branch_tip_exhaustion_is_retryable() {
    let f = Fixture::new().await;
    let service = service(&f, "exhaust", |_| ()).await;
    service.compare(request(&f), 42).await.unwrap();
    // A tracking symref the inventory never rewrites, at a commit no publication contains.
    let clone = f.root.path().join("exhaust/42");
    let tree = git(&clone, &["rev-parse", "refs/remotes/origin/main^{tree}"]).await;
    let orphan = git(
        &clone,
        &[
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.com",
            "commit-tree",
            &tree,
            "-m",
            "orphan",
        ],
    )
    .await;
    git(&clone, &["update-ref", "refs/heads/orphan", &orphan]).await;
    git(
        &clone,
        &[
            "symbolic-ref",
            "refs/remotes/origin/ghost",
            "refs/heads/orphan",
        ],
    )
    .await;
    let repo = harnx_review::model::Repository {
        id: 42,
        name: f.repo(),
        default_branch: "main".into(),
    };
    let mut handle = service
        .cache
        .acquire(&repo, harnx_review::model::Source::Github)
        .await
        .unwrap();
    let error = service
        .cache
        .branch_tip(&mut handle, &repo, "ghost")
        .await
        .unwrap_err();
    assert_eq!(error.code, "preparing", "{error:?}");
    assert_eq!(error.status, 503);
    assert_eq!(error.retry_after_seconds, Some(2));
}

/// Transfer deadlines also apply without Unix supervision (Windows). Local Git commands
/// keep their shorter deadline, but a progressing fetch may run past it.
#[tokio::test(flavor = "multi_thread")]
async fn preparing_fetch_uses_transfer_deadline_not_local_git_deadline() {
    let f = Fixture::new().await;
    let mut config = f.config("transfer-deadline");
    config.limits.git_timeout = Duration::from_secs(2);
    config.limits.fetch_timeout = Duration::from_secs(15);
    let service = Service::new_shared(config, f.github()).await.unwrap();
    f.state.hold_git.store(true, Ordering::SeqCst);
    let entered = f.state.entered_git.notified();
    let release = async {
        entered.await;
        tokio::time::sleep(Duration::from_secs(3)).await;
        f.state.hold_git.store(false, Ordering::SeqCst);
        f.state.release_git.notify_waiters();
    };
    let compare = async { service.compare(request(&f), 42).await.unwrap() };
    tokio::time::timeout(Duration::from_secs(30), async {
        tokio::join!(compare, release);
    })
    .await
    .unwrap();
}

/// A preparation deadline is not followed by another wait for a cleanup's exclusive read
/// lock. Keep that lock held until the request has answered, not for a guessed duration.
#[tokio::test(flavor = "multi_thread")]
async fn preparing_pin_deadline_does_not_wait_for_cleanup_read_lock() {
    let f = Fixture::new().await;
    let service = service(&f, "cleanup-wait", short).await;
    compare_until_ready(&service, request(&f), 42).await;
    settle_refreshes(&service).await;
    let advanced = advance_feature(&f).await;
    let pin = pinned(&f, &advanced).await;
    let entered = hold(&f);
    let pending = spawn_compare(&service, pin.clone());
    tokio::time::timeout(BOUND, entered).await.unwrap();
    let cleanup = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(
            service
                .cache
                .config()
                .cache_root
                .join(".locks/42.read.lock"),
        )
        .unwrap();
    cleanup
        .try_lock()
        .expect("pin did not hand off its read lease");
    let result = tokio::time::timeout(PROMPT, pending)
        .await
        .expect("prepare_wait expired but request still waited for cleanup")
        .unwrap();
    assert_preparing(result);
    drop(cleanup);
    release(&f);
    compare_until_ready(&service, pin, 42).await;
}
