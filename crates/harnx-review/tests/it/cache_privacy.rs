// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::fixtures::{git, request, Fixture};
use harnx_review::{model::Source, Service};
use std::{
    fs,
    os::unix::fs::{symlink, MetadataExt, PermissionsExt},
    path::Path,
    sync::atomic::Ordering::SeqCst,
    time::Duration,
};

struct OrdinaryUmask(libc::mode_t);
impl OrdinaryUmask {
    fn set() -> Self {
        // nextest isolates this test in its own process. Restore for completeness.
        Self(unsafe { libc::umask(0o022) })
    }
}
impl Drop for OrdinaryUmask {
    fn drop(&mut self) {
        unsafe {
            libc::umask(self.0);
        }
    }
}

fn mode(path: &Path, permissions: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(permissions)).unwrap();
}

fn private_root(root: &Path) {
    let metadata = fs::symlink_metadata(root).unwrap();
    assert!(metadata.is_dir());
    assert_eq!(
        metadata.mode() & 0o777,
        0o700,
        "root must block unrelated UIDs before any Git fetch"
    );
    assert_eq!(metadata.uid(), unsafe { libc::geteuid() });
}

#[tokio::test]
async fn ordinary_umask_searchable_parent_keeps_cold_and_warm_objects_private() {
    let f = Fixture::new().await;
    let _umask = OrdinaryUmask::set();
    let parent = searchable_parent();
    let mut config = f.config("private");
    config.cache_root = parent.path().join("cache");
    let root = config.cache_root.clone();
    let service = Service::new(config.clone(), f.github()).await.unwrap();
    private_root(&root);
    f.state.hold_git.store(true, SeqCst);
    let cold = {
        let service = service.clone();
        let compare = request(&f);
        tokio::spawn(async move { service.compare(compare, 42).await })
    };
    wait_for_fetch(&f).await;
    private_root(&root);
    assert!(!root.join("42").exists());
    assert!(staged_repository(&root).is_dir());
    f.state.hold_git.store(false, SeqCst);
    f.state.release_git.notify_waiters();
    let comparison = cold.await.unwrap().unwrap();
    let live = root.join("42");
    assert_objects(&live);
    private_root(&root);

    fs::write(f.checkout.join("edit.txt"), b"new private revision\n").unwrap();
    git(&f.checkout, &["commit", "-am", "private warm update"]).await;
    f.push().await;
    let new_head = git(&f.checkout, &["rev-parse", "HEAD"]).await;
    let handle = service
        .cache
        .acquire(&comparison.snapshot.repo, Source::Github)
        .await
        .unwrap();
    f.state.hold_git.store(true, SeqCst);
    let warm = {
        let service = service.clone();
        let repo = comparison.snapshot.repo.clone();
        tokio::spawn(async move {
            let mut handle = handle;
            service.cache.refresh(&mut handle, &repo, true).await
        })
    };
    wait_for_fetch(&f).await;
    assert!(!live.exists());
    assert_objects(&staged_repository(&root).join("repository"));
    private_root(&root);
    f.state.hold_git.store(false, SeqCst);
    f.state.release_git.notify_waiters();
    warm.await.unwrap().unwrap();
    assert_objects(&live);
    private_root(&root);
    drop(service);
    let restarted = Service::new(config, f.github()).await.unwrap();
    assert_eq!(
        restarted
            .compare(request(&f), 42)
            .await
            .unwrap()
            .snapshot
            .head_sha,
        new_head
    );
    private_root(&root);
}

async fn wait_for_fetch(f: &Fixture) {
    tokio::time::timeout(Duration::from_secs(10), f.state.entered_git.notified())
        .await
        .unwrap();
}

fn staged_repository(root: &Path) -> std::path::PathBuf {
    fs::read_dir(root)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(".clone-")
        })
        .unwrap()
}

fn assert_objects(repository: &Path) {
    assert!(!fs::read_dir(repository.join("objects/pack"))
        .unwrap()
        .collect::<Vec<_>>()
        .is_empty());
    assert!(!fs::read_dir(repository.join("refs/remotes/origin"))
        .unwrap()
        .collect::<Vec<_>>()
        .is_empty());
}

#[tokio::test]
async fn existing_insecure_root_is_rejected_without_sweep_lock_or_fetch() {
    let f = Fixture::new().await;
    let _umask = OrdinaryUmask::set();
    let parent = searchable_parent();
    let mut config = f.config("insecure");
    config.cache_root = parent.path().join("existing");
    let root = &config.cache_root;
    fs::create_dir(root).unwrap();
    mode(root, 0o755);
    let residue = root.join(".clone-update-private-data");
    fs::create_dir(&residue).unwrap();
    fs::write(residue.join("private-object"), b"prior cached contents").unwrap();
    assert!(Service::new(config.clone(), f.github()).await.is_err());
    assert_eq!(
        fs::read(residue.join("private-object")).unwrap(),
        b"prior cached contents"
    );
    assert_eq!(fs::metadata(root).unwrap().mode() & 0o777, 0o755);
    assert!(!root.join(".owner.lock").exists());
    // Operator recovery uses a new private root; startup never chmods legacy data.
    let recovered = Service::new(f.config("replacement"), f.github())
        .await
        .unwrap();
    assert_eq!(recovered.git.metrics.fetches.load(SeqCst), 0);
    private_root(&recovered.cache.config().cache_root);
}

#[tokio::test]
async fn symlink_roots_locks_and_unsafe_parents_are_rejected_but_parent_aliases_resolve() {
    let f = Fixture::new().await;
    let target = f.root.path().join("target");
    fs::create_dir(&target).unwrap();
    mode(&target, 0o700);
    let link = f.root.path().join("link");
    symlink(&target, &link).unwrap();
    assert!(Service::new(f.config("link"), f.github()).await.is_err());
    assert!(!target.join(".owner.lock").exists());
    let via_parent = Service::new(f.config("link/nested/cache"), f.github())
        .await
        .unwrap();
    assert_eq!(
        via_parent.cache.config().cache_root,
        fs::canonicalize(target.join("nested/cache")).unwrap()
    );
    private_root(&via_parent.cache.config().cache_root);
    let sentinel = f.root.path().join("sentinel");
    fs::write(&sentinel, b"do not modify").unwrap();
    symlink(&sentinel, target.join(".owner.lock")).unwrap();
    assert!(Service::new(f.config("target"), f.github()).await.is_err());
    assert_eq!(fs::read(&sentinel).unwrap(), b"do not modify");
    assert!(Service::new(f.config("sentinel"), f.github())
        .await
        .is_err());
    let parent = searchable_parent();
    mode(parent.path(), 0o777);
    let mut unsafe_config = f.config("unsafe");
    unsafe_config.cache_root = parent.path().join("cache");
    assert!(Service::new(unsafe_config, f.github()).await.is_err());
    assert!(!parent.path().join("cache").exists());
}

#[tokio::test]
async fn configured_local_checkout_permissions_and_inode_are_never_changed() {
    let f = Fixture::new().await;
    mode(&f.checkout, 0o755);
    let before = fs::metadata(&f.checkout).unwrap();
    let index = fs::read(f.checkout.join(".git/index")).unwrap();
    let service = Service::new(f.local_config("local-cache"), f.github())
        .await
        .unwrap();
    let mut compare = request(&f);
    compare.source = Source::Local;
    let comparison = service.compare(compare, 42).await.unwrap();
    let repo = comparison.snapshot.repo;
    let mut handle = service.cache.acquire(&repo, Source::Local).await.unwrap();
    service
        .cache
        .refresh(&mut handle, &repo, true)
        .await
        .unwrap();
    assert_eq!(handle.path, fs::canonicalize(&f.checkout).unwrap());
    let after = fs::metadata(&f.checkout).unwrap();
    assert_eq!(
        (after.dev(), after.ino(), after.mode()),
        (before.dev(), before.ino(), before.mode())
    );
    assert_eq!(fs::read(f.checkout.join(".git/index")).unwrap(), index);
    assert!(!service.cache.config().cache_root.join("42").exists());
}

fn searchable_parent() -> tempfile::TempDir {
    // Deliberately outside nextest's private TMPDIR: otherwise its 0700 ancestor
    // would hide a world-readable cache and mask this regression's precondition.
    let parent = tempfile::Builder::new()
        .prefix("review-privacy-")
        .tempdir_in("/tmp")
        .unwrap();
    mode(parent.path(), 0o755);
    for ancestor in fs::canonicalize(parent.path()).unwrap().ancestors() {
        assert_ne!(
            fs::metadata(ancestor).unwrap().mode() & 0o001,
            0,
            "{} must be searchable by unrelated UIDs",
            ancestor.display()
        );
    }
    parent
}
