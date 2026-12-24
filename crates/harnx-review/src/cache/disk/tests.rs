// SPDX-License-Identifier: MIT OR Apache-2.0

use super::super::layout::{touch_used, write_binding, USED};
use super::super::{Binding, Cache, ObjectProvenance};
use crate::config::{Limits, ServiceConfig, SourceMode};
use crate::git::Git;
use crate::github::{Backend, Github};
use std::time::{Duration, SystemTime};

async fn cache(root: &std::path::Path) -> std::sync::Arc<Cache> {
    cache_with(root, Limits::default()).await
}

pub(in crate::cache) async fn cache_with(
    root: &std::path::Path,
    limits: Limits,
) -> std::sync::Arc<Cache> {
    let config = ServiceConfig {
        public_base: url::Url::parse("http://127.0.0.1:8086/review/").unwrap(),
        cache_root: root.to_path_buf(),
        source_mode: SourceMode::GithubOnly,
        local_repos: Vec::new(),
        local_root: None,
        web_assets: None,
        limits,
        askpass: "/bin/true".into(),
    };
    let git = Git::new(config.limits.clone(), config.askpass.clone(), false);
    let github = Github::new(Backend::Pat(None)).unwrap();
    Cache::open(config, github, git).await.unwrap()
}

fn backdate(repository: &std::path::Path) {
    std::fs::OpenOptions::new()
        .write(true)
        .open(repository.join(USED))
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(3600))
        .unwrap();
}

/// A reader that touches the LRU marker after the scan picked its repository as a victim
/// keeps the clone: eviction rechecks the marker under the victim's locks.
#[tokio::test]
async fn shared_cache_eviction_rechecks_the_used_marker_under_lock() {
    let dir = tempfile::tempdir().unwrap();
    let cache = cache(&dir.path().join("cache")).await;
    let maintenance = cache.locks.try_maintenance().unwrap().unwrap();
    let repository = cache.repo_path(42);
    std::fs::create_dir(&repository).unwrap();
    let binding = Binding {
        provenance: ObjectProvenance::VerifiedGithubHeads,
        repo_id: 42,
        last_used: 0,
        last_fetch: 0,
        inventory_generation: 1,
        publishing: false,
    };
    write_binding(&repository, &binding).await.unwrap();
    touch_used(&repository).await.unwrap();
    backdate(&repository);
    let (entries, _) = cache.disk_entries().await.unwrap();
    let victim = entries.iter().find(|entry| entry.id == 42).unwrap();
    // A read lands between the scan and the eviction.
    touch_used(&repository).await.unwrap();
    assert!(
        !cache.evict(victim, &maintenance).await.unwrap(),
        "evicted a just-used clone"
    );
    assert!(repository.is_dir());
    // With no read since the scan, the same victim goes.
    backdate(&repository);
    let (entries, _) = cache.disk_entries().await.unwrap();
    let victim = entries.iter().find(|entry| entry.id == 42).unwrap();
    assert!(cache.evict(victim, &maintenance).await.unwrap());
    assert!(!repository.exists());
}

/// A live writer's stage is about to become a repository, so its bytes count against the
/// cache cap until the rename. Publication keeps the maintenance lock, so no scan can see
/// the stage halfway between its two names and count it as nothing.
#[tokio::test]
async fn shared_cache_admission_counts_live_stage_bytes() {
    const MIB: u64 = 1024 * 1024;
    let dir = tempfile::tempdir().unwrap();
    let limits = Limits {
        max_repo_bytes: MIB,
        max_cache_bytes: 3 * MIB / 2,
        ..Limits::default()
    };
    let cache = cache_with(&dir.path().join("cache"), limits).await;
    let stage = cache.config.cache_root.join(".clone-77-abcdefghijklmnop");
    std::fs::create_dir(&stage).unwrap();
    std::fs::write(stage.join("pack"), vec![1u8; MIB as usize]).unwrap();
    // The stage's writer is alive, so the sweep leaves it alone.
    let writer = cache.locks.try_write(77).unwrap().unwrap();
    let maintenance = cache.locks.try_maintenance().unwrap().unwrap();
    let error = cache.reserve(42, &maintenance).await.unwrap_err();
    assert_eq!(
        error.message,
        "cache full; active repositories cannot be evicted"
    );
    assert!(stage.is_dir());
    // Once its writer is gone the stage is residue: swept, and the room is back.
    drop(writer);
    cache.reserve(42, &maintenance).await.unwrap();
    assert!(!stage.exists());
}

/// Blocking deletion releases its copies before the caller clears the marker. Both
/// finalizers must keep their originals across that gap, including normal completion.
#[tokio::test]
async fn condemned_cleanup_excludes_writers_and_readers_through_marker_clear() {
    for sweep in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let cache = cache(&dir.path().join("cache")).await;
        let repository = cache.repo_path(42);
        std::fs::create_dir(&repository).unwrap();
        cache.locks.condemn(42).unwrap();
        *cache.locks.before_clear_condemned.lock().unwrap() = Some(|locks, id| {
            // This runs after remove_tree's blocking closure has returned and dropped
            // its guard copies, but before the still-visible marker can affect a rival.
            let marker = locks.condemned_path(id).unwrap();
            let root = marker.parent().unwrap().parent().unwrap();
            assert!(!root.join(id.to_string()).exists());
            assert!(locks.is_condemned(id).unwrap());
            assert!(locks.try_write(id).unwrap().is_none());
            assert!(locks.try_read_exclusive(id).unwrap().is_none());
        });
        if sweep {
            cache.finish_condemned(42).await.unwrap();
        } else {
            let writer = cache.try_elect(42).unwrap().unwrap();
            cache.delete_condemned(&writer).await.unwrap();
        }
        assert!(cache.locks.before_clear_condemned.lock().unwrap().is_none());
        assert!(!repository.exists());
        assert!(!cache.locks.is_condemned(42).unwrap());
        // The next election must see an absent clone, not a stale resource-limit marker.
        let writer = cache.try_elect(42).unwrap().unwrap();
        cache.recover(&writer).await.unwrap();
        assert!(cache.locks.try_read_exclusive(42).unwrap().is_some());
    }
}

#[tokio::test]
async fn permanent_unbound_bytes_are_terminal_even_when_trusted_clones_are_busy() {
    let dir = tempfile::tempdir().unwrap();
    let limits = Limits {
        max_repo_bytes: 1024,
        max_cache_bytes: 2048,
        ..Limits::default()
    };
    let cache = cache_with(&dir.path().join("cache"), limits).await;
    let unbound = cache.repo_path(999);
    std::fs::create_dir(&unbound).unwrap();
    std::fs::write(unbound.join("keep"), vec![1; 1025]).unwrap();
    let trusted = cache.repo_path(43);
    std::fs::create_dir(&trusted).unwrap();
    write_binding(
        &trusted,
        &Binding {
            provenance: ObjectProvenance::VerifiedGithubHeads,
            repo_id: 43,
            last_used: super::super::now(),
            last_fetch: super::super::now(),
            inventory_generation: 1,
            publishing: false,
        },
    )
    .await
    .unwrap();
    touch_used(&trusted).await.unwrap();
    let reader = cache.locks.try_read(43).unwrap().unwrap();
    let maintenance = cache.locks.try_maintenance().unwrap().unwrap();
    let error = cache.reserve(42, &maintenance).await.unwrap_err();
    assert_eq!(error.code, "resource_limit");
    assert_eq!(error.message, super::permanent_capacity().message);
    assert_eq!(std::fs::read(unbound.join("keep")).unwrap(), vec![1; 1025]);
    drop(reader);
    assert_eq!(
        cache.reserve(42, &maintenance).await.unwrap_err().message,
        error.message
    );
    assert!(
        trusted.exists(),
        "releasing readers cannot repair permanent occupancy"
    );
    std::fs::remove_dir_all(unbound).unwrap();
    cache.reserve(42, &maintenance).await.unwrap();
}

/// Repository 43 is condemned and its deletion got as far as the binding; what remains
/// fills a root with room for one repository.
async fn cache_with_partial_deletion(root: &std::path::Path) -> std::sync::Arc<Cache> {
    let limits = Limits {
        max_repo_bytes: 1024,
        max_cache_bytes: 2048,
        max_repositories: 1,
        ..Limits::default()
    };
    let cache = cache_with(root, limits).await;
    let condemned = cache.repo_path(43);
    std::fs::create_dir(&condemned).unwrap();
    std::fs::write(condemned.join("remaining-pack"), vec![1; 1025]).unwrap();
    cache.locks.condemn(43).unwrap();
    cache
}

/// A finalizer can unlink the binding before its packfiles. The marker, not the
/// partially removed binding, distinguishes this from operator-owned occupancy.
#[tokio::test]
async fn condemned_partial_deletion_is_transient_capacity_contention() {
    let dir = tempfile::tempdir().unwrap();
    let cache = cache_with_partial_deletion(&dir.path().join("cache")).await;
    let condemned = cache.repo_path(43);
    let writer = cache.locks.try_write(43).unwrap().unwrap();
    let reader = cache.locks.try_read_exclusive(43).unwrap().unwrap();
    let maintenance = cache.locks.try_maintenance().unwrap().unwrap();
    let error = cache.reserve(42, &maintenance).await.unwrap_err();
    assert_eq!(
        error.message,
        "cache full; active repositories cannot be evicted"
    );
    assert!(condemned.is_dir());
    drop(reader);
    drop(writer);
    cache.reserve(42, &maintenance).await.unwrap();
    assert!(!condemned.exists());
}

/// The finalizer holds no maintenance lock, so it can delete the tree and clear the marker
/// after the scan counted the remaining bytes. Nothing is left for an operator to remove.
#[tokio::test]
async fn condemned_deletion_finishing_after_the_scan_is_transient_capacity_contention() {
    let dir = tempfile::tempdir().unwrap();
    let cache = cache_with_partial_deletion(&dir.path().join("cache")).await;
    let _writer = cache.locks.try_write(43).unwrap().unwrap();
    let _reader = cache.locks.try_read_exclusive(43).unwrap().unwrap();
    // The finalizer's locks keep the sweep away, so the first marker check is admission's.
    *cache.locks.before_is_condemned.lock().unwrap() = Some(|locks, id| {
        assert_eq!(id, 43);
        let marker = locks.condemned_path(id).unwrap();
        let root = marker.parent().unwrap().parent().unwrap();
        std::fs::remove_dir_all(root.join(id.to_string())).unwrap();
        locks.clear_condemned(id).unwrap();
    });
    let maintenance = cache.locks.try_maintenance().unwrap().unwrap();
    let error = cache.reserve(42, &maintenance).await.unwrap_err();
    assert!(cache.locks.before_is_condemned.lock().unwrap().is_none());
    assert_eq!(
        error.message,
        "cache full; active repositories cannot be evicted"
    );
    // The retry admits the work while the finalizer still holds the victim's locks.
    cache.reserve(42, &maintenance).await.unwrap();
}
