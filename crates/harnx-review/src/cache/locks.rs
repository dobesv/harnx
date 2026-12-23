// SPDX-License-Identifier: MIT OR Apache-2.0

//! Cross-process locks for a shared cache root.
//!
//! Every lock is an OS file lock on a file that is never deleted or replaced while the root is
//! in use, so two processes always lock the same inode. A lock belongs to its open file, so
//! each acquisition opens the file again: two tasks of one process exclude each other too.
//! Waiting polls `try_lock` with a short backoff and never blocks a Tokio worker.
//!
//! - `.maintenance.lock`: exclusive from quota admission to the end of a growing fetch, and
//!   for sweep and eviction.
//! - `.locks/<id>.write.lock`: exclusive for every mutation of repository `<id>`.
//! - `.locks/<id>.read.lock`: shared by every reader of `<id>`; exclusive only to delete the
//!   repository or to publish a cold clone into its absent directory.
//! - `.failures/<id>.condemned`: an oversize repository waiting for deletion.
//! - `.failures/<id>.json`: the last repository-wide writer failure, for backoff (`jobs.rs`).
//!
//! Order: write, then maintenance, then read exclusive. Sweep and eviction only try victim
//! locks. The one wait for read exclusive under maintenance is a cold publish, and it is
//! bounded: its directory is still absent, so readers only hold that lock for a moment and
//! never while waiting for anything else.

use super::privacy::open_lock_file;
use crate::error::{Error, Result};
use crate::policy;
use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

const LOCKS: &str = ".locks";
const FAILURES: &str = ".failures";
const MAINTENANCE: &str = ".maintenance.lock";

#[derive(Clone, Copy)]
enum Mode {
    Shared,
    Exclusive,
}

/// Paths of the root's lock files. Creating `.locks/` and `.failures/` and refusing them when
/// they are not real directories happens on every use, so a later symlink isn't followed.
#[derive(Clone)]
pub(crate) struct Locks {
    root: PathBuf,
    #[cfg(test)]
    pub(super) before_clear_condemned: Arc<std::sync::Mutex<Option<CondemnedHook>>>,
    #[cfg(test)]
    pub(super) before_is_condemned: Arc<std::sync::Mutex<Option<CondemnedHook>>>,
}

#[cfg(test)]
type CondemnedHook = fn(&Locks, u64);

/// A held file lock; the last clone releases it unless a supervised git inherited it.
#[derive(Clone)]
pub(crate) struct Held(Arc<File>);

impl Held {
    pub(crate) fn file(&self) -> &File {
        &self.0
    }
}

/// Lock and marker directories are private to the service user.
#[cfg(unix)]
const PRIVATE_DIRECTORY: u32 = 0o700;

impl Locks {
    pub(super) fn new(root: &Path) -> anyhow::Result<Self> {
        let locks = Self {
            root: root.to_owned(),
            #[cfg(test)]
            before_clear_condemned: Arc::default(),
            #[cfg(test)]
            before_is_condemned: Arc::default(),
        };
        for name in [LOCKS, FAILURES] {
            locks
                .directory(name)
                .map_err(|_| anyhow::anyhow!("cache {name} must be a directory, not a link"))?;
        }
        Ok(locks)
    }

    fn directory(&self, name: &str) -> Result<PathBuf> {
        let path = self.root.join(name);
        match std::fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_dir() => Ok(path),
            Ok(_) => Err(Error::internal()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let builder = std::fs::DirBuilder::new();
                #[cfg(unix)]
                let builder = {
                    use std::os::unix::fs::DirBuilderExt;
                    let mut builder = builder;
                    builder.mode(PRIVATE_DIRECTORY);
                    builder
                };
                match builder.create(&path) {
                    Ok(()) => Ok(path),
                    // A concurrent process created it; check what it is.
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                        let metadata =
                            std::fs::symlink_metadata(&path).map_err(|_| Error::internal())?;
                        metadata
                            .is_dir()
                            .then_some(path)
                            .ok_or_else(Error::internal)
                    }
                    Err(_) => Err(Error::internal()),
                }
            }
            Err(_) => Err(Error::internal()),
        }
    }

    fn repo_lock(&self, id: u64, kind: &str) -> Result<PathBuf> {
        Ok(self.directory(LOCKS)?.join(format!("{id}.{kind}.lock")))
    }

    pub(super) fn condemned_path(&self, id: u64) -> Result<PathBuf> {
        Ok(self.directory(FAILURES)?.join(format!("{id}.condemned")))
    }

    pub(super) fn is_condemned(&self, id: u64) -> Result<bool> {
        #[cfg(test)]
        if let Some(hook) = self
            .before_is_condemned
            .lock()
            .map_err(|_| Error::internal())?
            .take()
        {
            hook(self, id);
        }
        match std::fs::symlink_metadata(self.condemned_path(id)?) {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(_) => Err(Error::internal()),
        }
    }

    /// Durable before any ref publication: new readers refuse the repository from here on.
    pub(super) fn condemn(&self, id: u64) -> Result<()> {
        let file = open_lock_file(&self.condemned_path(id)?).map_err(|_| Error::internal())?;
        file.sync_all().map_err(|_| Error::internal())
    }

    fn failure_path(&self, id: u64) -> Result<PathBuf> {
        Ok(self.directory(FAILURES)?.join(format!("{id}.json")))
    }

    /// The repository-wide failure record, if any. Links and oversized files count as none.
    pub(super) fn read_failure(&self, id: u64) -> Result<Option<Vec<u8>>> {
        let path = self.failure_path(id)?;
        match std::fs::symlink_metadata(&path) {
            Ok(metadata)
                if metadata.is_file() && metadata.len() <= policy::SIDECAR_BYTES as u64 =>
            {
                match std::fs::read(&path) {
                    Ok(bytes) => Ok(Some(bytes)),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
                    Err(_) => Err(Error::internal()),
                }
            }
            Ok(_) => Ok(None),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(_) => Err(Error::internal()),
        }
    }

    /// Called by the writer holding the repository's write lock. Replaced atomically.
    pub(super) fn write_failure(&self, id: u64, bytes: &[u8]) -> Result<()> {
        let directory = self.directory(FAILURES)?;
        let mut temp = tempfile::Builder::new()
            .prefix(&format!("{id}.json."))
            .suffix(".tmp")
            .tempfile_in(directory)
            .map_err(|_| Error::internal())?;
        std::io::Write::write_all(&mut temp, bytes).map_err(|_| Error::internal())?;
        temp.persist(self.failure_path(id)?)
            .map_err(|_| Error::internal())?;
        Ok(())
    }

    pub(super) fn clear_failure(&self, id: u64) -> Result<()> {
        match std::fs::remove_file(self.failure_path(id)?) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err(Error::internal()),
        }
    }

    /// Repository ids with a condemned marker.
    pub(super) fn condemned(&self) -> Result<Vec<u64>> {
        let entries =
            std::fs::read_dir(self.directory(FAILURES)?).map_err(|_| Error::internal())?;
        let mut ids = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|_| Error::internal())?;
            if let Some(id) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.strip_suffix(".condemned"))
                .and_then(|id| id.parse().ok())
            {
                ids.push(id);
            }
        }
        Ok(ids)
    }

    pub(super) fn clear_condemned(&self, id: u64) -> Result<()> {
        #[cfg(test)]
        if let Some(hook) = self
            .before_clear_condemned
            .lock()
            .map_err(|_| Error::internal())?
            .take()
        {
            hook(self, id);
        }
        match std::fs::remove_file(self.condemned_path(id)?) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err(Error::internal()),
        }
    }

    pub(super) async fn read(&self, id: u64) -> Result<Held> {
        wait(&self.repo_lock(id, "read")?, Mode::Shared, None).await
    }

    pub(super) fn try_read(&self, id: u64) -> Result<Option<Held>> {
        attempt(&self.repo_lock(id, "read")?, Mode::Shared)
    }

    pub(super) async fn read_exclusive(&self, id: u64) -> Result<Held> {
        wait(&self.repo_lock(id, "read")?, Mode::Exclusive, None).await
    }

    pub(super) async fn read_exclusive_within(
        &self,
        id: u64,
        limit: Duration,
    ) -> Result<Option<Held>> {
        match wait(&self.repo_lock(id, "read")?, Mode::Exclusive, Some(limit)).await {
            Ok(held) => Ok(Some(held)),
            Err(error) if error.code == "lock_busy" => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub(super) fn try_read_exclusive(&self, id: u64) -> Result<Option<Held>> {
        attempt(&self.repo_lock(id, "read")?, Mode::Exclusive)
    }

    pub(super) async fn write(&self, id: u64) -> Result<Held> {
        wait(&self.repo_lock(id, "write")?, Mode::Exclusive, None).await
    }

    pub(super) fn try_write(&self, id: u64) -> Result<Option<Held>> {
        attempt(&self.repo_lock(id, "write")?, Mode::Exclusive)
    }

    /// Growing writers wait at most the clone/fetch timeout for the root's other writer.
    pub(super) async fn maintenance_within(&self, limit: Duration) -> Result<Held> {
        wait(&self.root.join(MAINTENANCE), Mode::Exclusive, Some(limit)).await
    }

    pub(super) fn try_maintenance(&self) -> Result<Option<Held>> {
        attempt(&self.root.join(MAINTENANCE), Mode::Exclusive)
    }
}

fn attempt(path: &Path, mode: Mode) -> Result<Option<Held>> {
    let file = open_lock_file(path).map_err(|_| Error::internal())?;
    let locked = match mode {
        Mode::Shared => file.try_lock_shared(),
        Mode::Exclusive => file.try_lock(),
    };
    match locked {
        Ok(()) => Ok(Some(Held(Arc::new(file)))),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(_)) => Err(Error::internal()),
    }
}

async fn wait(path: &Path, mode: Mode, limit: Option<Duration>) -> Result<Held> {
    let started = Instant::now();
    let mut delay = Duration::from_millis(policy::LOCK_POLL_MIN_MILLIS);
    loop {
        if let Some(held) = attempt(path, mode)? {
            return Ok(held);
        }
        if limit.is_some_and(|limit| started.elapsed() >= limit) {
            return Err(busy());
        }
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(Duration::from_millis(policy::LOCK_POLL_MAX_MILLIS));
    }
}

pub(super) fn busy() -> Error {
    Error::new(
        axum::http::StatusCode::SERVICE_UNAVAILABLE,
        "lock_busy",
        "repository is busy; retry shortly",
    )
}
