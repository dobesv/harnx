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
    blocking_with_lease(held, move || {
        match std::fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_dir() => std::fs::remove_dir_all(&path),
            Ok(_) => std::fs::remove_file(&path),
            Err(error) => Err(error),
        }
        .or_else(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                Ok(())
            } else {
                Err(error)
            }
        })
    })
    .await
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
                remove_entry(&entry.path())?;
            }
        }
        Ok(())
    }

    fn remove_entry(path: &Path) -> io::Result<()> {
        let metadata = fs::symlink_metadata(path)?;
        if metadata.is_dir() {
            fs::remove_dir_all(path)
        } else {
            fs::remove_file(path)
        }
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
