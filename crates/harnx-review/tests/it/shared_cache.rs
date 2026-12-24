// SPDX-License-Identifier: MIT OR Apache-2.0

//! The shared local cache root: separate processes, writer crashes, recovery and the sweep.
//!
//! Cross-process tests re-run this test binary as a worker (`worker_entry` below) pointed at
//! the parent's fixture server, so both sides use real OS locks in different processes.

use super::fixtures::{advance_feature, fixture_config, fixture_github, set_last_used, Fixture};
use harnx_review::{
    cache::RepoState,
    model::{CompareRequest, RepoName, Source},
    Service,
};
use std::{
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{atomic::Ordering, Arc},
    time::{Duration, Instant, SystemTime},
};

const WORKER_ENV: &str = "HARNX_REVIEW_TEST_WORKER";
const WORKER_TEST: &str = "shared_cache::worker_entry";
const LONG: Duration = Duration::from_secs(600);

/// Runs one comparison in its own process when the parent test asks for it, and prints how
/// many fetches it ran and what it got. A no-op in ordinary test runs.
#[test]
fn worker_entry() {
    let Ok(spec) = std::env::var(WORKER_ENV) else {
        return;
    };
    let job: serde_json::Value = serde_json::from_str(&spec).unwrap();
    let text = |key: &str| job[key].as_str().map(str::to_owned);
    let millis = |key: &str| job[key].as_u64().map(Duration::from_millis);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async move {
        let mut config = fixture_config(PathBuf::from(text("root").unwrap()));
        config.limits.fetch_timeout = millis("timeout").unwrap();
        if let Some(interval) = millis("interval") {
            config.limits.fetch_interval = interval;
        }
        if let Some(wait) = millis("prepare_wait") {
            config.limits.prepare_wait = wait;
        }
        let github = fixture_github(
            PathBuf::from(text("token").unwrap()),
            url::Url::parse(&text("url").unwrap()).unwrap(),
        );
        let service = Service::new(config, github).await.unwrap();
        let mut compare = request();
        if let Some(head) = text("head") {
            compare.head = head;
        }
        if let Some(base) = text("base") {
            compare.base = Some(base);
            compare.repo_id = Some(42);
        }
        compare.merge_base_sha = text("merge_base");
        let result = loop {
            let result = service.compare(compare.clone(), 42).await;
            if result
                .as_ref()
                .is_err_and(|error| error.code == "preparing")
            {
                if let Some(progress) = text("progress") {
                    std::fs::write(progress, b"preparing").unwrap();
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    continue;
                }
            }
            break result;
        };
        let outcome = match result {
            Ok(comparison) => serde_json::json!({"head": comparison.snapshot.head_sha}),
            Err(error) => serde_json::json!({"error": error.code}),
        };
        let mut outcome = outcome;
        outcome["fetches"] = service.git.metrics.fetches.load(Ordering::SeqCst).into();
        // libtest prints its own status on the same line, so keep the marker on its own line.
        println!("\nWORKER {outcome}");
    });
}

pub(super) fn request() -> CompareRequest {
    CompareRequest {
        repo: RepoName::new("owner", "repo").unwrap(),
        repo_id: None,
        base: Some("main".into()),
        merge_base_sha: None,
        head: "feature/name".into(),
        source: Source::Github,
        base_label: None,
        head_label: None,
    }
}

/// One comparison run by a separate worker process against the shared root.
pub(super) struct Worker {
    job: serde_json::Value,
    path: Option<std::ffi::OsString>,
}

impl Worker {
    pub(super) fn new(f: &Fixture, root: &Path) -> Self {
        Self {
            job: serde_json::json!({
                "root": root,
                "url": f.url.as_str(),
                "token": f.root.path().join("token"),
                "timeout": LONG.as_millis() as u64,
            }),
            path: None,
        }
    }

    pub(super) fn timeout(mut self, timeout: Duration) -> Self {
        self.job["timeout"] = (timeout.as_millis() as u64).into();
        self
    }

    /// A worker that treats every inventory as due for a refresh.
    pub(super) fn eager(mut self) -> Self {
        self.job["interval"] = 0.into();
        self
    }

    /// How long the worker's request waits for a clone or fetch before `preparing`.
    pub(super) fn prepare_wait(mut self, wait: Duration) -> Self {
        self.job["prepare_wait"] = (wait.as_millis() as u64).into();
        self
    }

    fn progress(mut self, path: &Path) -> Self {
        self.job["progress"] = path.to_string_lossy().as_ref().into();
        self
    }

    /// Pins the comparison to exact commits, as a permalink does.
    pub(super) fn pinned(mut self, base: &str, head: &str, merge_base: &str) -> Self {
        self.job["base"] = base.into();
        self.job["head"] = head.into();
        self.job["merge_base"] = merge_base.into();
        self
    }

    /// Runs the worker's git through `gate` (see `Gate`).
    pub(super) fn gated(mut self, gate: &Gate) -> Self {
        self.path = Some(gate.path());
        self
    }

    pub(super) fn spawn(self) -> Child {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([WORKER_TEST, "--exact", "--nocapture", "--test-threads=1"])
            .env(WORKER_ENV, self.job.to_string())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(path) = self.path {
            command.env("PATH", path);
        }
        command.spawn().unwrap()
    }
}

fn spawn_worker(f: &Fixture, root: &Path, fetch_timeout: Duration) -> Child {
    Worker::new(f, root).timeout(fetch_timeout).spawn()
}

/// Waits for a worker and returns what it reported: `fetches`, and `head` or `error`.
pub(super) async fn outcome(child: Child) -> serde_json::Value {
    let output = tokio::task::spawn_blocking(move || child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "worker failed: {stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let line = stdout
        .lines()
        .find_map(|line| line.strip_prefix("WORKER "))
        .unwrap_or_else(|| panic!("worker printed no result: {stdout}"));
    serde_json::from_str(line).unwrap()
}

/// Waits for a worker whose comparison must succeed and returns the fetches it ran.
pub(super) async fn finish(child: Child) -> u64 {
    let outcome = outcome(child).await;
    assert!(outcome["error"].is_null(), "worker failed: {outcome}");
    outcome["fetches"].as_u64().unwrap()
}

/// A `git` on `PATH` that pauses the first `git update-ref` after `arm`, which is how a head
/// refresh publishes its refs: the writer has already marked the binding `publishing`.
pub(super) struct Gate {
    dir: PathBuf,
}

impl Gate {
    pub(super) fn new(parent: &Path) -> Self {
        let dir = parent.join("gate");
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        let git = std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .map(|dir| dir.join("git"))
            .find(|git| git.is_file())
            .unwrap();
        let d = dir.display();
        let script = format!(
            "#!/bin/sh\n\
             for arg in \"$@\"; do\n\
             if [ \"$arg\" = update-ref ] && [ -f '{d}/armed' ]; then\n\
             rm -f '{d}/armed'; : > '{d}/reached'\n\
             while [ ! -f '{d}/release' ]; do sleep 0.02; done\n\
             if [ -f '{d}/abort' ]; then exit 1; fi\n\
             fi\n\
             done\n\
             exec '{}' \"$@\"\n",
            git.display()
        );
        let wrapper = dir.join("bin/git");
        std::fs::write(&wrapper, script).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
        Self { dir }
    }

    fn path(&self) -> std::ffi::OsString {
        let paths = std::env::var_os("PATH").unwrap();
        std::env::join_paths(
            std::iter::once(self.dir.join("bin")).chain(std::env::split_paths(&paths)),
        )
        .unwrap()
    }

    pub(super) fn arm(&self) {
        std::fs::write(self.dir.join("armed"), b"").unwrap();
    }

    /// Waits until a writer is paused inside its publication.
    pub(super) async fn reached(&self) {
        let start = Instant::now();
        while !self.dir.join("reached").exists() {
            assert!(
                start.elapsed() < Duration::from_secs(60),
                "no writer reached the gate"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    pub(super) fn release(&self) {
        std::fs::write(self.dir.join("release"), b"").unwrap();
    }

    /// Lets the paused `git update-ref` fail without touching any ref.
    pub(super) fn abort(&self) {
        std::fs::write(self.dir.join("abort"), b"").unwrap();
        self.release();
    }
}

pub(super) async fn shared(f: &Fixture, root: &Path) -> Arc<Service> {
    Service::new(fixture_config(root.to_path_buf()), f.github())
        .await
        .unwrap()
}

pub(super) fn stages(root: &Path) -> Vec<String> {
    std::fs::read_dir(root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.starts_with(".clone-") || name.starts_with(".evict-"))
        .collect()
}

/// Polls until no writer holds repository 42's write lock, and returns how long that took.
pub(super) async fn writer_gone(service: &Service, bound: Duration) -> Duration {
    let start = Instant::now();
    while service.cache.try_elect(42).unwrap().is_none() {
        assert!(
            start.elapsed() < bound,
            "a dead writer's lock outlived {bound:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    start.elapsed()
}

#[tokio::test(flavor = "multi_thread")]
async fn shared_cache_two_processes_share_one_cold_clone() {
    let f = Fixture::new().await;
    let root = f.root.path().join("shared");
    f.state.hold_git.store(true, Ordering::SeqCst);
    let entered = f.state.entered_git.notified();
    let first = spawn_worker(&f, &root, LONG);
    entered.await;
    f.state.hold_git.store(false, Ordering::SeqCst);
    let progress = root.join("second-preparing");
    let mut second = Worker::new(&f, &root)
        .prepare_wait(Duration::from_millis(100))
        .progress(&progress)
        .spawn();
    // The second process finds the first one's writer and waits for it rather than cloning.
    let observer = shared(&f, &root).await;
    tokio::time::timeout(Duration::from_secs(30), async {
        while !progress.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        observer.cache.probe(42).await.unwrap(),
        RepoState::WriterRunning
    );
    assert!(second.try_wait().unwrap().is_none());
    f.state.release_git.notify_waiters();
    assert_eq!(finish(first).await, 1);
    assert_eq!(finish(second).await, 0, "the second process cloned again");
    assert_eq!(observer.cache.probe(42).await.unwrap(), RepoState::Ready);
    assert!(stages(&root).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn shared_cache_restarted_process_reuses_the_clone() {
    let f = Fixture::new().await;
    let root = f.root.path().join("shared");
    assert_eq!(finish(spawn_worker(&f, &root, LONG)).await, 1);
    let calls = f.state.git_calls.load(Ordering::SeqCst);
    assert_eq!(finish(spawn_worker(&f, &root, LONG)).await, 0);
    assert_eq!(f.state.git_calls.load(Ordering::SeqCst), calls);
}

/// SIGKILLs a cold writer while its git is stuck, then checks the orphaned git keeps the
/// write lock until the supervisor's deadline kills it, and that the next writer recovers.
async fn killed_writer_recovers(f: &Fixture, expect_held: bool) {
    let root = f.root.path().join("shared");
    let timeout = Duration::from_secs(3);
    let entered = f.state.entered_git.notified();
    let mut writer = spawn_worker(f, &root, timeout);
    let observer = shared(f, &root).await;
    let ready = async {
        if f.state.hold_git.load(Ordering::SeqCst) {
            entered.await;
        } else {
            f.state.emitted_git_progress.notified().await;
        }
    };
    tokio::pin!(ready);
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            tokio::select! {
                () = &mut ready => break,
                () = tokio::time::sleep(Duration::from_millis(10)) => {
                    assert!(writer.try_wait().unwrap().is_none(), "writer exited before fetch readiness");
                }
            }
        }
    })
    .await
    .expect("writer never reached the held fetch or emitted progress");
    assert!(
        writer.try_wait().unwrap().is_none(),
        "writer exited before kill"
    );
    writer.kill().unwrap();
    writer.wait().unwrap();
    if expect_held {
        assert_eq!(
            observer.cache.probe(42).await.unwrap(),
            RepoState::WriterRunning,
            "the write lock went away while the writer's git could still write"
        );
    }
    // Fetch timeout plus the kill grace, with slack for a loaded machine.
    writer_gone(&observer, timeout + Duration::from_secs(10)).await;
    assert_eq!(observer.cache.probe(42).await.unwrap(), RepoState::Absent);
    assert!(
        !root.join("42").exists(),
        "a dead writer published its stage"
    );
    f.state.hold_git.store(false, Ordering::SeqCst);
    f.state.trickle_fetch.store(false, Ordering::SeqCst);
    f.state.release_git.notify_waiters();
    assert_eq!(finish(spawn_worker(f, &root, LONG)).await, 1);
    assert!(
        stages(&root).is_empty(),
        "recovery left {:?}",
        stages(&root)
    );
    assert_eq!(observer.cache.probe(42).await.unwrap(), RepoState::Ready);
}

#[tokio::test(flavor = "multi_thread")]
async fn shared_cache_sigkilled_writer_with_blocked_remote_recovers() {
    let f = Fixture::new().await;
    f.state.hold_git.store(true, Ordering::SeqCst);
    killed_writer_recovers(&f, true).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn shared_cache_sigkilled_writer_with_progressing_transfer_recovers() {
    let f = Fixture::new().await;
    f.state.trickle_fetch.store(true, Ordering::SeqCst);
    // Bytes keep arriving, so only the supervisor's deadline ends this git.
    killed_writer_recovers(&f, true).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn shared_cache_idle_ttl_defaults_to_fourteen_days() {
    let f = Fixture::new().await;
    let root = f.root.path().join("shared");
    let service = shared(&f, &root).await;
    assert_eq!(
        service.cache.config().limits.cache_idle_ttl,
        Duration::from_secs(14 * 86_400)
    );
    service.compare(request(), 42).await.unwrap();
    writer_gone(&service, Duration::from_secs(30)).await;
    let day = Duration::from_secs(86_400);
    set_last_used(&root.join("42"), SystemTime::now() - 13 * day);
    service.cache.sweep().await.unwrap();
    assert!(root.join("42").exists(), "13 idle days reclaimed the clone");
    set_last_used(&root.join("42"), SystemTime::now() - 15 * day);
    service.cache.sweep().await.unwrap();
    assert!(!root.join("42").exists(), "15 idle days kept the clone");
    assert!(stages(&root).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn shared_cache_shorter_idle_ttl_reclaims_sooner() {
    let f = Fixture::new().await;
    let root = f.root.path().join("shared");
    let mut config = fixture_config(root.clone());
    config.limits.cache_idle_ttl = Duration::from_secs(86_400);
    let service = Service::new(config, f.github()).await.unwrap();
    service.compare(request(), 42).await.unwrap();
    writer_gone(&service, Duration::from_secs(30)).await;
    set_last_used(
        &root.join("42"),
        SystemTime::now() - Duration::from_secs(2 * 86_400),
    );
    service.cache.sweep().await.unwrap();
    assert!(!root.join("42").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn shared_cache_sweep_spares_live_stages_and_old_layouts() {
    let f = Fixture::new().await;
    let root = f.root.path().join("shared");
    let service = shared(&f, &root).await;
    let lease = service.cache.elect(43).await.unwrap();
    let live = root.join(".clone-43-AbCdEfGhIjKlMnOp");
    let dead = root.join(".clone-44-AbCdEfGhIjKlMnOp");
    let tombstone = root.join(".evict-45-AbCdEfGhIjKlMnOp");
    let old = root.join("instances/0123456789abcdef");
    for dir in [&live, &dead, &tombstone, &old] {
        std::fs::create_dir_all(dir.join("objects")).unwrap();
    }
    service.cache.sweep().await.unwrap();
    assert!(live.exists(), "the sweep deleted a live writer's stage");
    assert!(!dead.exists());
    assert!(!tombstone.exists());
    assert!(old.exists(), "the sweep touched the old instances/ layout");
    drop(lease);
    service.cache.sweep().await.unwrap();
    assert!(!live.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn shared_cache_sweep_finishes_a_dead_writers_condemned_repository() {
    let f = Fixture::new().await;
    let root = f.root.path().join("shared");
    let service = shared(&f, &root).await;
    service.compare(request(), 42).await.unwrap();
    writer_gone(&service, Duration::from_secs(30)).await;
    // As if the writer died while waiting for readers to leave a condemned repository.
    std::fs::write(root.join(".failures/42.condemned"), b"").unwrap();
    let error = service.cache.acquire(&repository(), Source::Github).await;
    assert!(error.is_err(), "a condemned repository was served");
    service.cache.sweep().await.unwrap();
    assert!(!root.join("42").exists());
    assert!(!root.join(".failures/42.condemned").exists());
    // The next request clones again.
    service.compare(request(), 42).await.unwrap();
    assert!(root.join("42").exists());
}

pub(super) fn repository() -> harnx_review::model::Repository {
    harnx_review::model::Repository {
        id: 42,
        name: RepoName::new("owner", "repo").unwrap(),
        default_branch: "main".into(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn shared_cache_readers_join_an_interrupted_publication() {
    let f = Fixture::new().await;
    let root = f.root.path().join("shared");
    let service = shared(&f, &root).await;
    service.compare(request(), 42).await.unwrap();
    let fetches = service.git.metrics.fetches.load(Ordering::SeqCst);
    // A writer died between announcing a publication and finishing it.
    let binding = root.join("42/harnx-review-binding.json");
    let mut value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&binding).unwrap()).unwrap();
    value["publishing"] = true.into();
    std::fs::write(&binding, serde_json::to_vec(&value).unwrap()).unwrap();
    let restarted = shared(&f, &root).await;
    restarted.compare(request(), 42).await.unwrap();
    assert_eq!(
        restarted.git.metrics.fetches.load(Ordering::SeqCst),
        1,
        "a reader trusted refs from an unfinished publication"
    );
    let value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&binding).unwrap()).unwrap();
    assert_eq!(value["publishing"], false);
    assert!(fetches >= 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn shared_cache_any_number_of_services_open_the_same_root() {
    let f = Fixture::new().await;
    let root = f.root.path().join("shared");
    let first = Service::new(fixture_config(root.clone()), f.github())
        .await
        .unwrap();
    let second = Service::new(fixture_config(root.clone()), f.github())
        .await
        .unwrap();
    let third = Service::new(fixture_config(root), f.github())
        .await
        .unwrap();
    first.compare(request(), 42).await.unwrap();
    // The others reuse the clone the first one published instead of fetching again.
    second.compare(request(), 42).await.unwrap();
    third.compare(request(), 42).await.unwrap();
    assert_eq!(second.git.metrics.fetches.load(Ordering::SeqCst), 0);
    assert_eq!(third.git.metrics.fetches.load(Ordering::SeqCst), 0);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn shared_cache_rejects_linked_lock_and_failure_directories() {
    use std::os::unix::fs::PermissionsExt;
    for name in [".locks", ".failures"] {
        let f = Fixture::new().await;
        let root = f.root.path().join("shared");
        let elsewhere = f.root.path().join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::create_dir_all(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::os::unix::fs::symlink(&elsewhere, root.join(name)).unwrap();
        let error = Service::new(fixture_config(root), f.github())
            .await
            .err()
            .unwrap();
        assert!(
            format!("{error:#}").contains(&format!("cache {name} must be a directory, not a link")),
            "{error:#}"
        );
        assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
    }
}

/// Makes the next request treat the binding as due for a refresh.
pub(super) fn backdate_fetch(root: &Path) {
    let binding = root.join("42/harnx-review-binding.json");
    let mut value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&binding).unwrap()).unwrap();
    value["last_fetch"] = 0.into();
    std::fs::write(&binding, serde_json::to_vec(&value).unwrap()).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn shared_cache_sigkilled_warm_writer_keeps_serving_and_next_writer_cleans_up() {
    let f = Fixture::new().await;
    let root = f.root.path().join("shared");
    let service = shared(&f, &root).await;
    let old = service.compare(request(), 42).await.unwrap();
    let advanced = advance_feature(&f).await;
    backdate_fetch(&root);
    f.state.hold_git.store(true, Ordering::SeqCst);
    let entered = f.state.entered_git.notified();
    let timeout = Duration::from_secs(3);
    let mut writer = spawn_worker(&f, &root, timeout);
    entered.await;
    // Another process's warm fetch runs in place; this one keeps reading the published clone.
    let (handle, _) = service.verified_snapshot(&old.snapshot, 42).await.unwrap();
    drop(handle);
    // Leftovers a killed git can leave behind.
    let repo = root.join("42");
    let residue = [
        repo.join("objects/pack/tmp_pack_killed"),
        repo.join("refs/heads/stale.lock"),
    ];
    for path in &residue {
        std::fs::write(path, b"partial").unwrap();
    }
    writer.kill().unwrap();
    writer.wait().unwrap();
    assert!(
        service.cache.try_elect(42).unwrap().is_none(),
        "the write lock went away while the killed writer's git could still write"
    );
    let (handle, _) = service.verified_snapshot(&old.snapshot, 42).await.unwrap();
    drop(handle);
    let start = Instant::now();
    while service.cache.try_elect(42).unwrap().is_none() {
        assert!(start.elapsed() < timeout + Duration::from_secs(10));
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(repo.is_dir(), "the clone disappeared");
    f.state.hold_git.store(false, Ordering::SeqCst);
    f.state.release_git.notify_waiters();
    let current = service.compare(request(), 42).await.unwrap();
    assert_eq!(current.snapshot.head_sha, advanced);
    for path in &residue {
        assert!(!path.exists(), "{} survived recovery", path.display());
    }
}

pub(super) fn bounded(root: &Path) -> harnx_review::config::ServiceConfig {
    let mut config = fixture_config(root.to_path_buf());
    config.limits.max_repo_bytes = 64 * 1024;
    config.limits.max_cache_bytes = 3 * 64 * 1024;
    config
}

#[tokio::test(flavor = "multi_thread")]
async fn shared_cache_recovery_condemns_a_pack_a_killed_writer_installed() {
    let f = Fixture::new().await;
    let root = f.root.path().join("shared");
    let service = Service::new(bounded(&root), f.github()).await.unwrap();
    service.compare(request(), 42).await.unwrap();
    // A writer killed right after its pack landed never measured the clone.
    std::fs::write(
        root.join("42/objects/pack/pack-killed.pack"),
        vec![7u8; 128 * 1024],
    )
    .unwrap();
    backdate_fetch(&root);
    let error = service.compare(request(), 42).await.unwrap_err();
    assert_eq!(error.message, "repository disk limit exceeded");
    assert!(!root.join("42").exists());
    assert!(!root.join(".failures/42.condemned").exists());
    // The repository is small again, so the next request clones it.
    service.compare(request(), 42).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn shared_cache_reader_missing_pin_oversize_writer_and_queued_writer_all_finish() {
    let f = Fixture::new().await;
    let root = f.root.path().join("shared");
    let mut config = bounded(&root);
    config.limits.fetch_interval = Duration::ZERO;
    let service = Service::new(config, f.github()).await.unwrap();
    let old = service.compare(request(), 42).await.unwrap();
    let repository = old.snapshot.repo.clone();
    let mut reader = service
        .cache
        .acquire(&repository, Source::Github)
        .await
        .unwrap();
    // Grow the remote past the cap behind a new branch; the writer condemns the clone and
    // waits for the reader above.
    let payload: Vec<u8> = (0..4096u32)
        .flat_map(|n| {
            use sha2::Digest;
            sha2::Sha256::digest(n.to_le_bytes())
        })
        .collect();
    tokio::fs::write(f.checkout.join("growth"), payload)
        .await
        .unwrap();
    super::fixtures::git(&f.checkout, &["add", "growth"]).await;
    super::fixtures::git(&f.checkout, &["commit", "-m", "growth"]).await;
    f.push().await;
    let oid = super::fixtures::git(&f.checkout, &["rev-parse", "HEAD"]).await;
    super::fixtures::git(&f.remote, &["update-ref", "refs/heads/new-branch", &oid]).await;
    let oversize = {
        let service = service.clone();
        let mut compare = request();
        compare.head = "new-branch".into();
        tokio::spawn(async move { service.compare(compare, 42).await })
    };
    let condemned = root.join(".failures/42.condemned");
    tokio::time::timeout(Duration::from_secs(30), async {
        while !condemned.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    // A separate fixture authorizes repository 43, unlike the reader's id-42 API.
    let other_fixture = Fixture::new().await;
    other_fixture.state.id.store(43, Ordering::SeqCst);
    let other_service = Service::new(bounded(&root), other_fixture.github())
        .await
        .unwrap();
    let queued = {
        let service = other_service.clone();
        let mut other = repository.clone();
        other.id = 43;
        tokio::spawn(async move {
            let lease = service.cache.elect(43).await?;
            service.cache.clone_repository(&lease, &other).await
        })
    };
    // This admission error proves id 43 passed authorization and took maintenance while
    // id 42 was still waiting for its reader. It cannot evict that active repository.
    let queued = tokio::time::timeout(Duration::from_secs(30), queued)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert_eq!(
        queued.message,
        "cache full; active repositories cannot be evicted"
    );
    // The reader finds its pin missing and has to hand its lease off to a writer.
    let pinned = {
        let service = service.clone();
        tokio::spawn(async move {
            service
                .cache
                .ensure_commits(&mut reader, &repository, &[&oid])
                .await
        })
    };
    let all = async {
        let oversize = oversize.await.unwrap();
        let _ = pinned.await.unwrap();
        oversize
    };
    let oversize = tokio::time::timeout(Duration::from_secs(60), all)
        .await
        .expect("deadlock: reader, oversize writer and queued writer didn't all finish");
    assert_eq!(
        oversize.unwrap_err().message,
        "repository disk limit exceeded"
    );
    assert!(!condemned.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn shared_cache_eviction_waits_for_another_owners_reader() {
    let f = Fixture::new().await;
    let root = f.root.path().join("shared");
    let reading = shared(&f, &root).await;
    let comparison = reading.compare(request(), 42).await.unwrap();
    let (handle, _) = reading
        .verified_snapshot(&comparison.snapshot, 42)
        .await
        .unwrap();
    let sweeping = shared(&f, &root).await;
    writer_gone(&reading, Duration::from_secs(30)).await;
    set_last_used(
        &root.join("42"),
        SystemTime::now() - Duration::from_secs(30 * 86_400),
    );
    sweeping.cache.sweep().await.unwrap();
    assert!(root.join("42").is_dir(), "evicted under a reader");
    drop(handle);
    writer_gone(&reading, Duration::from_secs(30)).await;
    set_last_used(
        &root.join("42"),
        SystemTime::now() - Duration::from_secs(30 * 86_400),
    );
    sweeping.cache.sweep().await.unwrap();
    assert!(!root.join("42").exists());
}

/// Processes whose working directory or arguments mention `root`.
#[cfg(target_os = "linux")]
fn processes_in(root: &Path) -> Vec<String> {
    let needle = root.to_string_lossy().into_owned();
    std::fs::read_dir("/proc")
        .unwrap()
        .filter_map(|entry| {
            let entry = entry.ok()?;
            entry.file_name().to_str()?.parse::<u32>().ok()?;
            let cwd = std::fs::read_link(entry.path().join("cwd")).ok();
            let cmdline = std::fs::read(entry.path().join("cmdline")).ok()?;
            let cmdline = String::from_utf8_lossy(&cmdline).replace('\0', " ");
            let inside = cwd.is_some_and(|cwd| cwd.starts_with(root)) || cmdline.contains(&needle);
            inside.then_some(cmdline)
        })
        .collect()
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn shared_cache_timeout_and_cancellation_reap_git_before_releasing_locks() {
    let f = Fixture::new().await;
    let root = f.root.path().join("shared");
    f.state.hold_git.store(true, Ordering::SeqCst);
    let (service, _, running) = compare_until_git_is_held(&f, &root).await;
    let error = running.await.unwrap().unwrap_err();
    assert_eq!(error.code, "git_timeout");
    writer_gone(&service, Duration::from_secs(15)).await;
    assert_eq!(processes_in(&root), Vec::<String>::new());
    assert_eq!(service.cache.probe(42).await.unwrap(), RepoState::Absent);

    let (service, fetch_timeout, running) = compare_until_git_is_held(&f, &root).await;
    running.abort();
    let start = Instant::now();
    loop {
        // Inherited lock descriptors keep the lock held until git and its supervisor exit.
        let lease = service.cache.try_elect(42).unwrap();
        if lease.is_some() {
            assert_eq!(processes_in(&root), Vec::<String>::new());
            break;
        }
        // The writer job outlives the cancelled request, until its own fetch deadline.
        assert!(start.elapsed() < fetch_timeout + Duration::from_secs(15));
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    f.state.hold_git.store(false, Ordering::SeqCst);
    f.state.release_git.notify_waiters();
    assert!(!root.join("42").exists());
    let service = shared(&f, &root).await;
    service.compare(request(), 42).await.unwrap();
}

/// Starts a comparison whose fetch is held by the fixture's git server, and returns it with
/// its service and fetch timeout. The deadline has to be short, because the test waits for it,
/// but it also covers git's start-up and login. When that alone takes too long, this tries
/// again with twice the time.
#[cfg(target_os = "linux")]
async fn compare_until_git_is_held(
    f: &Fixture,
    root: &Path,
) -> (
    Arc<Service>,
    Duration,
    tokio::task::JoinHandle<harnx_review::error::Result<harnx_review::model::Comparison>>,
) {
    let mut fetch_timeout = Duration::from_secs(2);
    loop {
        let mut config = fixture_config(root.to_path_buf());
        config.limits.fetch_timeout = fetch_timeout;
        let service = Service::new(config, f.github()).await.unwrap();
        let mut running = {
            let service = service.clone();
            tokio::spawn(async move { service.compare(request(), 42).await })
        };
        tokio::select! {
            biased;
            () = f.state.entered_git.notified() => return (service, fetch_timeout, running),
            result = &mut running => {
                assert_eq!(result.unwrap().unwrap_err().code, "git_timeout");
            }
        }
        fetch_timeout *= 2;
        assert!(
            fetch_timeout <= Duration::from_secs(64),
            "git never reached the server"
        );
    }
}

/// A process that finds another process cloning answers `preparing` within its own wait
/// instead of blocking on the other's write lock, and runs no git itself.
#[tokio::test(flavor = "multi_thread")]
async fn shared_cache_other_process_clone_answers_preparing() {
    let f = Fixture::new().await;
    let root = f.root.path().join("shared");
    let service = shared(&f, &root).await;
    f.state.hold_git.store(true, Ordering::SeqCst);
    let entered = f.state.entered_git.notified();
    let cloning = {
        let service = service.clone();
        tokio::spawn(async move { service.compare(request(), 42).await })
    };
    entered.await;
    let start = Instant::now();
    let worker = Worker::new(&f, &root)
        .prepare_wait(Duration::from_millis(300))
        .spawn();
    let reported = outcome(worker).await;
    assert_eq!(reported["error"], "preparing", "{reported}");
    assert_eq!(reported["fetches"], 0);
    assert!(start.elapsed() < Duration::from_secs(30));
    f.state.hold_git.store(false, Ordering::SeqCst);
    f.state.release_git.notify_waiters();
    cloning.await.unwrap().unwrap();
}
