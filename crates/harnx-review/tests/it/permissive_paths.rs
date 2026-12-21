// SPDX-License-Identifier: MIT OR Apache-2.0

//! #3526: the cache never checks or changes the mode or ownership of existing paths, so
//! harnx-review starts and works under `umask 0002`, in group-writable ancestors, in a
//! pre-created group-writable root, and through symlinked roots or ancestors.

use crate::{
    fixtures::{git, request, Fixture},
    local_mode::process::{client, configure, hosted_listening_base, listening_base},
    nats_auth::fixture::AuthFixture,
};
use axum::http::StatusCode;
use harnx_review::{auth::config::OAuthProvider, model::Source, Service};
use std::{
    fs,
    os::unix::fs::{symlink, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

/// Sets the process umask to `0002` for the test. nextest runs each test in its own process.
struct GroupWritableUmask(libc::mode_t);
impl GroupWritableUmask {
    fn set() -> Self {
        Self(unsafe { libc::umask(0o002) })
    }
}
impl Drop for GroupWritableUmask {
    fn drop(&mut self) {
        unsafe {
            libc::umask(self.0);
        }
    }
}

fn mode(path: &Path, bits: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(bits)).unwrap();
}

fn mode_of(path: &Path) -> u32 {
    fs::metadata(path).unwrap().mode() & 0o777
}

/// A `0775` directory in `/tmp`, outside nextest's private `0700` TMPDIR. Under a `0700`
/// user-owned ancestor the old ancestor walk skipped its checks for everything below, so these
/// tests would not have noticed the regression they guard against.
fn group_writable_parent() -> Option<tempfile::TempDir> {
    let parent = match tempfile::Builder::new()
        .prefix("review-permissive-")
        .tempdir_in("/tmp")
    {
        Ok(parent) => parent,
        Err(error)
            if error.kind() == std::io::ErrorKind::PermissionDenied
                || error.raw_os_error() == Some(libc::EROFS) =>
        {
            eprintln!("SKIP: writable /tmp with non-private ancestors unavailable: {error}");
            return None;
        }
        Err(error) => panic!("probe writable /tmp: {error}"),
    };
    mode(parent.path(), 0o775);
    for ancestor in fs::canonicalize(parent.path()).unwrap().ancestors() {
        assert_ne!(
            mode_of(ancestor) & 0o077,
            0,
            "{} is a private ancestor and would mask the old check",
            ancestor.display()
        );
    }
    Some(parent)
}

/// A `0775` directory, like `~/.cache` under the user-private-group umask.
fn group_writable_dir(path: &Path) -> PathBuf {
    fs::create_dir_all(path).unwrap();
    mode(path, 0o775);
    path.to_owned()
}

/// Starts the real service on `root`, clones cold, pushes a new commit, fetches it warm,
/// and compares both before and after a restart.
async fn clone_fetch_and_compare(f: &Fixture, root: &Path) {
    let mut config = f.config("permissive");
    config.cache_root = root.to_owned();
    let service = Service::new(config.clone(), f.github()).await.unwrap();
    let cold = service.compare(request(f), 42).await.unwrap();
    assert!(
        service
            .git
            .metrics
            .fetches
            .load(std::sync::atomic::Ordering::SeqCst)
            > 0
    );
    assert!(service.cache.config().cache_root.join("42").is_dir());

    fs::write(f.checkout.join("edit.txt"), b"group-writable revision\n").unwrap();
    git(&f.checkout, &["commit", "-am", "warm update"]).await;
    f.push().await;
    let new_head = git(&f.checkout, &["rev-parse", "HEAD"]).await;
    let mut handle = service
        .cache
        .acquire(&cold.snapshot.repo, Source::Github)
        .await
        .unwrap();
    service
        .cache
        .refresh(&mut handle, &cold.snapshot.repo, true)
        .await
        .unwrap();
    drop(handle);
    drop(service);

    let restarted = Service::new(config, f.github()).await.unwrap();
    let warm = restarted.compare(request(f), 42).await.unwrap();
    assert_eq!(warm.snapshot.head_sha, new_head);
    assert!(!warm.files.is_empty());
}

#[tokio::test]
async fn precreated_group_writable_root_under_group_writable_ancestor() {
    let f = Fixture::new().await;
    let _umask = GroupWritableUmask::set();
    let Some(parent) = group_writable_parent() else {
        return;
    };
    let ancestor = group_writable_dir(&parent.path().join("ancestor"));
    let root = group_writable_dir(&ancestor.join("cache"));
    clone_fetch_and_compare(&f, &root).await;
    // An existing root's mode is never changed.
    assert_eq!(mode_of(&root), 0o775);
    assert_eq!(mode_of(&ancestor), 0o775);
}

#[tokio::test]
async fn root_that_is_a_symlink_to_a_directory() {
    let f = Fixture::new().await;
    let _umask = GroupWritableUmask::set();
    let Some(parent) = group_writable_parent() else {
        return;
    };
    let ancestor = group_writable_dir(&parent.path().join("ancestor"));
    let real = group_writable_dir(&ancestor.join("real"));
    let link = ancestor.join("link");
    symlink(&real, &link).unwrap();
    clone_fetch_and_compare(&f, &link).await;
    assert!(real.join("42").is_dir());
}

#[tokio::test]
async fn root_under_a_symlinked_ancestor() {
    let f = Fixture::new().await;
    let _umask = GroupWritableUmask::set();
    let Some(parent) = group_writable_parent() else {
        return;
    };
    let real_parent = group_writable_dir(&parent.path().join("real-parent"));
    let alias = parent.path().join("alias");
    symlink(&real_parent, &alias).unwrap();
    clone_fetch_and_compare(&f, &alias.join("cache")).await;
    assert!(real_parent.join("cache/42").is_dir());
}

#[tokio::test]
async fn two_services_share_a_group_writable_root() {
    let f = Fixture::new().await;
    let _umask = GroupWritableUmask::set();
    let Some(parent) = group_writable_parent() else {
        return;
    };
    let ancestor = group_writable_dir(&parent.path().join("ancestor"));
    let root = group_writable_dir(&ancestor.join("cache"));
    let mut config = f.config("shared");
    config.cache_root = root.clone();
    let first = Service::new(config.clone(), f.github()).await.unwrap();
    let second = Service::new(config, f.github()).await.unwrap();
    first.compare(request(&f), 42).await.unwrap();
    // The second service finds the clone the first one published.
    second.compare(request(&f), 42).await.unwrap();
    assert!(root.join("42").is_dir());
}

/// Spawns a local-mode process and waits until it answers.
async fn ready_local(mut command: tokio::process::Command) -> tokio::process::Child {
    let mut child = command.spawn().unwrap();
    let url = tokio::time::timeout(Duration::from_secs(120), listening_base(&mut child))
        .await
        .unwrap();
    assert_ready(&url).await;
    child
}

/// Spawns an OAuth-mode process on `root` under umask `0002` and waits until it answers.
async fn ready_hosted(f: &AuthFixture, root: &Path) -> tokio::process::Child {
    let auth_config = f.write_auth_config().await;
    let mut child = group_writable_command(f.git.root.path())
        .arg("--auth-config")
        .arg(auth_config)
        .arg("--addr")
        .arg("127.0.0.1:0")
        .arg("--cache-root")
        .arg(root)
        .arg("--github-token-file")
        .arg(f.git.root.path().join("token"))
        .env("HARNX_NATS_URL", f.nats_url())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let url = tokio::time::timeout(Duration::from_secs(120), hosted_listening_base(&mut child))
        .await
        .unwrap();
    assert_ready(&url).await;
    child
}

/// A pre-created `0775` cache root under a group-writable ancestor.
fn group_writable_root(parent: &tempfile::TempDir) -> PathBuf {
    let ancestor = group_writable_dir(&parent.path().join("ancestor"));
    group_writable_dir(&ancestor.join("cache"))
}

#[tokio::test]
async fn local_and_hosted_processes_share_one_cache_root() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let Some(parent) = group_writable_parent() else {
        return;
    };
    let root = group_writable_root(&parent);
    let mut local = local_command(&f);
    local.arg("--cache-root").arg(&root);
    let _local = ready_local(local).await;
    let _hosted = ready_hosted(&f, &root).await;
}

/// The real binary run through `sh` so it starts under umask `0002`, as under a
/// user-private-group login, without an `unsafe` `pre_exec` hook. `exec` keeps the binary as
/// the child, so `kill_on_drop` still reaches it.
fn group_writable_command(home: &Path) -> tokio::process::Command {
    let mut shell = tokio::process::Command::new("sh");
    shell.args([
        "-c",
        "umask 0002 && exec \"$@\"",
        "sh",
        env!("CARGO_BIN_EXE_harnx-review"),
    ]);
    configure(shell, home)
}

async fn assert_ready(base: &str) {
    let response = client()
        .get(format!("{base}api/config"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

fn local_command(f: &AuthFixture) -> tokio::process::Command {
    let mut command = group_writable_command(f.git.root.path());
    command
        .env(
            "HARNX_REVIEW_GITHUB_TOKEN_FILE",
            f.git.root.path().join("missing-token"),
        )
        .env("HARNX_NATS_URL", f.nats_url())
        .stderr(Stdio::piped());
    command
}

#[tokio::test]
async fn nats_local_process_starts_under_umask_0002_with_group_writable_cache_root_env() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let Some(parent) = group_writable_parent() else {
        return;
    };
    let root = group_writable_root(&parent);
    let mut local = local_command(&f);
    local.env("HARNX_REVIEW_CACHE_ROOT", &root);
    let _child = ready_local(local).await;
    assert_eq!(mode_of(&root), 0o775);
}

#[tokio::test]
async fn nats_local_process_starts_under_umask_0002_with_explicit_group_writable_cache_root() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let Some(parent) = group_writable_parent() else {
        return;
    };
    let root = group_writable_root(&parent);
    let mut local = local_command(&f);
    local.arg("--cache-root").arg(&root);
    let _child = ready_local(local).await;
    assert_eq!(mode_of(&root), 0o775);
}

#[tokio::test]
async fn nats_hosted_process_starts_under_umask_0002_with_group_writable_cache_root() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let Some(parent) = group_writable_parent() else {
        return;
    };
    let root = group_writable_root(&parent);
    let _child = ready_hosted(&f, &root).await;
    assert_eq!(mode_of(&root), 0o775);
}
