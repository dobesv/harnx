// SPDX-License-Identifier: MIT OR Apache-2.0

//! Names and files inside the cache root: bindings, the LRU marker, stages, tombstones and
//! the git residue a killed writer leaves.

use super::{locks::Held, Binding};
use crate::error::{Error, Result};
use std::{
    path::{Path, PathBuf},
    time::SystemTime,
};

pub(super) const BINDING: &str = "harnx-review-binding.json";
/// Zero-byte file whose mtime records the last read. Readers touch it under their lease;
/// eviction picks and rechecks victims by it. The binding stays writer-only.
pub(super) const USED: &str = "harnx-review-used";
pub(super) const STAGE_PREFIX: &str = ".clone-";
pub(super) const TOMBSTONE_PREFIX: &str = ".evict-";
pub(super) const NONCE_LEN: usize = 16;

/// Only the writer calls this. A unique temp name keeps a dead writer's leftovers apart.
pub(super) async fn write_binding(path: &Path, binding: &Binding) -> Result<()> {
    let bytes = serde_json::to_vec(binding).map_err(|_| Error::internal())?;
    let temp = tempfile::Builder::new()
        .prefix(&format!("{BINDING}."))
        .suffix(".tmp")
        .rand_bytes(NONCE_LEN)
        .tempfile_in(path)
        .map_err(|_| Error::internal())?;
    tokio::fs::write(temp.path(), bytes)
        .await
        .map_err(|_| Error::internal())?;
    temp.persist(path.join(BINDING))
        .map_err(|_| Error::internal())?;
    Ok(())
}

/// Records a read for LRU. Called under the read lease, so the directory exists.
pub(super) async fn touch_used(path: &Path) -> Result<()> {
    let path = path.join(USED);
    tokio::task::spawn_blocking(move || {
        let file = super::privacy::open_lock_file(&path)?;
        file.set_modified(SystemTime::now())
    })
    .await
    .map_err(|_| Error::internal())?
    .map_err(|_| Error::internal())
}

pub(super) async fn used_time(path: &Path) -> Option<SystemTime> {
    let metadata = tokio::fs::symlink_metadata(path.join(USED)).await.ok()?;
    metadata
        .is_file()
        .then(|| metadata.modified().ok())
        .flatten()
}

/// A real directory, not a link. Missing is `false`.
pub(super) async fn is_directory(path: &Path) -> Result<bool> {
    match tokio::fs::symlink_metadata(path).await {
        Ok(metadata) => Ok(metadata.is_dir()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(Error::internal()),
    }
}

/// Deletes a tree without following links. Missing is fine.
pub(super) async fn remove_tree(path: PathBuf, held: impl Send + 'static) -> Result<()> {
    blocking_with_lease(held, move || remove_entry(&path)).await
}

/// Git pack files are read-only. Windows requires clearing that attribute before deletion;
/// keep the retry inside the same blocking operation and its cancellation-safe leases.
// qual:allow(iosp) — The failed deletion selects the Windows attribute-repair retry under the same lease.
fn remove_entry(path: &Path) -> std::io::Result<()> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let remove = || {
        if metadata.is_dir() {
            std::fs::remove_dir_all(path)
        } else {
            std::fs::remove_file(path)
        }
    };
    let result = remove();
    #[cfg(windows)]
    if result.is_err() {
        make_writable(path)?;
        return remove();
    }
    result
}

/// Never follow symlinks or junctions when repairing a dead writer's read-only files.
#[cfg(any(windows, test))]
// qual:allow(iosp) — Recursive repair must check each entry for links before descending or changing its attributes.
fn make_writable(path: &Path) -> std::io::Result<()> {
    let metadata = std::fs::symlink_metadata(path)?;
    #[cfg(not(windows))]
    if metadata.is_symlink() {
        return Ok(());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if !repairable_windows_entry(metadata.is_symlink(), metadata.file_attributes()) {
            return Ok(());
        }
    }
    let mut permissions = metadata.permissions();
    if permissions.readonly() {
        // Production calls this only on Windows; Unix use is confined to temp-tree tests.
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        std::fs::set_permissions(path, permissions)?;
    }
    if metadata.is_dir() {
        for entry in std::fs::read_dir(path)? {
            make_writable(&entry?.path())?;
        }
    }
    Ok(())
}

/// Some reparse tags aren't classified as symlinks by Rust. Reject the attribute itself,
/// before touching permissions or descending, even for a non-symlink reparse entry.
#[cfg(any(windows, test))]
fn repairable_windows_entry(is_symlink: bool, attributes: u32) -> bool {
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    !is_symlink && attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0
}

/// `spawn_blocking` outlives cancellation of its waiter. Keep exclusion in the closure,
/// not just in the async caller, until the last filesystem operation has finished.
async fn blocking_with_lease(
    held: impl Send + 'static,
    operation: impl FnOnce() -> std::io::Result<()> + Send + 'static,
) -> Result<()> {
    tokio::task::spawn_blocking(move || {
        let _held = held;
        operation()
    })
    .await
    .map_err(|_| Error::internal())?
    .map_err(|_| Error::internal())
}

/// Caller holds the repository's write lock and maintenance.
pub(super) async fn create_stage(root: &Path, id: u64) -> Result<PathBuf> {
    Ok(tempfile::Builder::new()
        .prefix(&format!("{STAGE_PREFIX}{id}-"))
        .rand_bytes(NONCE_LEN)
        .tempdir_in(root)
        .map_err(|_| Error::internal())?
        .keep())
}

/// Caller holds the repository's write lock: any stage of `id` is a dead writer's.
pub(super) async fn remove_stages(root: &Path, id: u64, write: &Held) -> Result<()> {
    let mut entries = tokio::fs::read_dir(root)
        .await
        .map_err(|_| Error::internal())?;
    while let Some(entry) = entries.next_entry().await.map_err(|_| Error::internal())? {
        if entry.file_name().to_str().and_then(stage_id) == Some(id) {
            remove_tree(entry.path(), write.clone()).await?;
        }
    }
    Ok(())
}

/// Synchronous on purpose: a cancelled async rename could land after the locks are gone.
pub(super) async fn publish_stage(stage: PathBuf, path: PathBuf) -> Result<()> {
    std::fs::rename(stage, path).map_err(|_| Error::internal())
}

/// Recovery steps for files a killed git leaves behind. Caller holds the write lock, so no
/// git that could still write to the repository is running.
pub(super) async fn remove_git_residue(path: &Path, write: Held) -> Result<()> {
    let path = path.to_owned();
    blocking_with_lease(write, move || residue::remove(&path)).await
}

mod residue {
    use super::BINDING;
    use std::{fs, io, path::Path};

    const PACK_TEMPS: [&str; 5] = [
        "tmp_pack_",
        "tmp_idx_",
        "tmp_rev_",
        "tmp_mtimes_",
        "tmp_bitmap_",
    ];
    const OBJECT_TEMPS: [&str; 2] = ["tmp_obj_", "incoming-"];

    pub(super) fn remove(repo: &Path) -> io::Result<()> {
        remove_matching(&repo.join("objects/pack"), &|name| {
            PACK_TEMPS.iter().any(|prefix| name.starts_with(prefix))
        })?;
        remove_matching(&repo.join("objects"), &|name| {
            OBJECT_TEMPS.iter().any(|prefix| name.starts_with(prefix))
        })?;
        // HEAD.lock, config.lock, packed-refs.lock and dead writers' binding temp files.
        remove_matching(repo, &|name| {
            name.ends_with(".lock")
                || name.starts_with(&format!("{BINDING}.")) && name.ends_with(".tmp")
        })?;
        remove_ref_locks(&repo.join("refs"))
    }

    fn remove_matching(directory: &Path, matches: &dyn Fn(&str) -> bool) -> io::Result<()> {
        let entries = match fs::read_dir(directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        for entry in entries {
            let entry = entry?;
            if entry.file_name().to_str().is_some_and(matches) {
                super::remove_entry(&entry.path())?;
            }
        }
        Ok(())
    }

    // qual:allow(iosp) — an iterative walk that deletes stale ref locks as it finds them.
    fn remove_ref_locks(directory: &Path) -> io::Result<()> {
        let mut pending = vec![directory.to_owned()];
        while let Some(directory) = pending.pop() {
            let entries = match fs::read_dir(&directory) {
                Ok(entries) => entries,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            for entry in entries {
                let entry = entry?;
                let kind = entry.file_type()?;
                if kind.is_dir() {
                    pending.push(entry.path());
                } else if kind.is_file()
                    && entry
                        .file_name()
                        .to_str()
                        .is_some_and(|name| name.ends_with(".lock"))
                {
                    fs::remove_file(entry.path())?;
                }
            }
        }
        Ok(())
    }
}

/// `.clone-<id>-<16 alphanumerics>`; other `.clone-*` names are old-format residue.
pub(super) fn stage_id(name: &str) -> Option<u64> {
    nonce_name(name, STAGE_PREFIX)
}

pub(super) fn tombstone_id(name: &str) -> Option<u64> {
    nonce_name(name, TOMBSTONE_PREFIX)
}

fn nonce_name(name: &str, prefix: &str) -> Option<u64> {
    let (id, nonce) = name.strip_prefix(prefix)?.split_once('-')?;
    (nonce.len() == NONCE_LEN && nonce.bytes().all(|byte| byte.is_ascii_alphanumeric()))
        .then(|| id.parse().ok())
        .flatten()
}
#[cfg(test)]
mod tests {
    use super::*;

    /// Cancellation must not let another writer, reader or sweep overlap blocking deletion.
    #[tokio::test]
    async fn cancelled_cleanup_keeps_its_locks_until_blocking_work_finishes() {
        use super::super::locks::Locks;
        use std::time::Duration;

        for residue_only in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let locks = Locks::new(dir.path()).unwrap();
            let path = dir.path().join("42");
            std::fs::create_dir_all(path.join("objects/pack")).unwrap();
            std::fs::write(path.join("HEAD.lock"), b"").unwrap();
            let write = locks.try_write(42).unwrap().unwrap();
            let read = locks.try_read_exclusive(42).unwrap().unwrap();
            let maintenance = locks.try_maintenance().unwrap().unwrap();
            let (entered, started) = tokio::sync::oneshot::channel();
            let (release, wait) = std::sync::mpsc::channel();
            let deleting = path.clone();
            let task = tokio::spawn(blocking_with_lease(
                (write.clone(), read, maintenance),
                move || {
                    entered.send(()).unwrap();
                    wait.recv().unwrap();
                    if residue_only {
                        residue::remove(&deleting)
                    } else {
                        std::fs::remove_dir_all(deleting)
                    }
                },
            ));
            started.await.unwrap();
            task.abort();
            assert!(task.await.unwrap_err().is_cancelled());
            drop(write);
            assert!(locks.try_write(42).unwrap().is_none());
            assert!(locks.try_read_exclusive(42).unwrap().is_none());
            assert!(locks.try_maintenance().unwrap().is_none());
            release.send(()).unwrap();
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    // Tuple fields can drop one at a time. Retry until all three
                    // acquisitions succeed together, dropping partial sets each time.
                    if matches!(
                        (
                            locks.try_write(42).unwrap(),
                            locks.try_maintenance().unwrap(),
                            locks.try_read_exclusive(42).unwrap(),
                        ),
                        (Some(_write), Some(_maintenance), Some(_read))
                    ) {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
            assert!(!path.join("HEAD.lock").exists());
            assert_eq!(path.exists(), residue_only);
        }
    }

    #[test]
    fn only_new_format_names_are_stages_or_tombstones() {
        assert_eq!(stage_id(".clone-42-abcdefghijklmnop"), Some(42));
        assert_eq!(tombstone_id(".evict-7-ABCDEFGHIJKLMNO1"), Some(7));
        for old in [
            ".clone-abc123",
            ".clone-update-x1y2z3",
            ".clone-evict-a1b2c3",
            ".clone-42-short",
            "instances",
        ] {
            assert_eq!(stage_id(old), None, "{old}");
            assert_eq!(tombstone_id(old), None, "{old}");
        }
    }
}

#[cfg(test)]
mod readonly_tests {
    use super::*;

    #[tokio::test]
    async fn cleanup_removes_readonly_git_packs_and_residue() {
        let dir = tempfile::tempdir().unwrap();
        let repository = dir.path().join("42");
        let pack = repository.join("objects/pack/pack-1.pack");
        std::fs::create_dir_all(pack.parent().unwrap()).unwrap();
        std::fs::write(&pack, b"pack").unwrap();
        let mut permissions = std::fs::metadata(&pack).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&pack, permissions).unwrap();
        let write = super::super::locks::Locks::new(dir.path())
            .unwrap()
            .try_write(42)
            .unwrap()
            .unwrap();
        remove_tree(repository.clone(), write).await.unwrap();
        assert!(!repository.exists());

        std::fs::create_dir_all(pack.parent().unwrap()).unwrap();
        let residue = pack.parent().unwrap().join("tmp_pack_dead");
        std::fs::write(&residue, b"incomplete").unwrap();
        let mut permissions = std::fs::metadata(&residue).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&residue, permissions).unwrap();
        super::residue::remove(&repository).unwrap();
        assert!(!residue.exists());
    }

    #[test]
    fn writable_repair_clears_attributes_recursively() {
        let dir = tempfile::tempdir().unwrap();
        let pack = dir.path().join("objects/pack/pack-1.pack");
        std::fs::create_dir_all(pack.parent().unwrap()).unwrap();
        std::fs::write(&pack, b"pack").unwrap();
        let mut permissions = std::fs::metadata(&pack).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&pack, permissions).unwrap();
        make_writable(dir.path()).unwrap();
        assert!(!std::fs::metadata(&pack).unwrap().permissions().readonly());
    }

    #[cfg(unix)]
    #[test]
    fn writable_repair_does_not_follow_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let keep = outside.path().join("keep");
        std::fs::write(&keep, b"keep").unwrap();
        let mut permissions = std::fs::metadata(&keep).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&keep, permissions).unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("link")).unwrap();
        make_writable(dir.path()).unwrap();
        assert!(std::fs::metadata(&keep).unwrap().permissions().readonly());
        remove_entry(dir.path()).unwrap();
        assert!(keep.exists());
    }
}

#[cfg(test)]
mod reparse_policy_tests {
    use super::repairable_windows_entry;

    /// Junction fixtures alone can short-circuit on is_symlink. Exercise the independent
    /// attribute policy used by make_writable with that classification explicitly false.
    #[test]
    fn windows_reparse_attribute_blocks_repair_without_symlink_classification() {
        const READONLY: u32 = 0x1;
        const DIRECTORY: u32 = 0x10;
        const REPARSE_POINT: u32 = 0x400;
        for ordinary in [0, READONLY, DIRECTORY, READONLY | DIRECTORY] {
            assert!(repairable_windows_entry(false, ordinary));
            assert!(!repairable_windows_entry(false, ordinary | REPARSE_POINT));
            assert!(!repairable_windows_entry(true, ordinary));
        }
    }
}

#[cfg(test)]
#[cfg(windows)]
mod reparse_windows_tests {
    use super::*;

    #[tokio::test]
    async fn windows_junction_repair_and_cleanup_leave_external_readonly_target_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let keep = outside.path().join("keep");
        std::fs::write(&keep, b"external target").unwrap();
        let mut permissions = std::fs::metadata(&keep).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&keep, permissions).unwrap();
        let link = dir.path().join("junction");
        let output = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(outside.path())
            .output()
            .unwrap();
        assert!(output.status.success(), "mklink /J failed: {output:?}");
        use std::os::windows::fs::MetadataExt;
        assert_ne!(
            std::fs::symlink_metadata(&link).unwrap().file_attributes() & 0x400,
            0
        );
        make_writable(dir.path()).unwrap();
        assert!(std::fs::metadata(&keep).unwrap().permissions().readonly());
        remove_tree(dir.path().to_owned(), ()).await.unwrap();
        assert_eq!(std::fs::read(&keep).unwrap(), b"external target");
        assert!(std::fs::metadata(&keep).unwrap().permissions().readonly());
        // The fixture owns the external file; make its cleanup possible after assertions.
        make_writable(outside.path()).unwrap();
    }
}
