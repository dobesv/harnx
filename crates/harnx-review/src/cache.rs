// SPDX-License-Identifier: MIT OR Apache-2.0

//! The clone cache. One root may be shared by every local-mode process of an OS user on a
//! host; hosted mode owns its root alone. See `locks.rs` for the cross-process protocol and
//! `writer.rs` for the writer side (`WriteLease`).

use std::sync::atomic::AtomicU64;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::{collections::HashMap, path::PathBuf, sync::Arc};

use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, OwnedMutexGuard};

use crate::{
    config::{ServiceConfig, SourceMode},
    error::{Error, Result},
    git::Git,
    github::Github,
    model::{Repository, Source},
};

/// Old bindings did not attest the objects fetched from a mutable GitHub name.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ObjectProvenance {
    VerifiedGithubHeads,
}

/// `harnx-review-binding.json`. Only a writer holding the repository's write lock rewrites it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    provenance: ObjectProvenance,
    repo_id: u64,
    /// When a writer last wrote the binding. LRU uses the `harnx-review-used` marker instead.
    #[serde(default)]
    last_used: u64,
    last_fetch: u64,
    /// Bumped, with `publishing` set, before a head refresh publishes refs; `publishing` is
    /// cleared afterwards. Readers use the pair as a seqlock around tracking-ref reads.
    #[serde(default)]
    inventory_generation: u64,
    #[serde(default)]
    publishing: bool,
}

#[derive(Default)]
struct Entry {
    /// Serializes local-checkout handles in this process, one request at a time. Managed
    /// writers use the repository's write file lock instead (see `WriteLease`).
    checkout: Arc<Mutex<()>>,
    /// Local checkouts only; managed repositories keep `last_fetch` in the binding.
    last_fetch: AtomicU64,
}

pub use privacy::Ownership;

pub struct Cache {
    config: ServiceConfig,
    github: Arc<Github>,
    git: Arc<Git>,
    entries: std::sync::Mutex<HashMap<u64, Arc<Entry>>>,
    locks: locks::Locks,
    jobs: jobs::Jobs,
    /// Writer jobs are spawned tasks that own an `Arc` of the cache.
    me: std::sync::Weak<Cache>,
    // OS lock releases on crashes. Exclusive in hosted mode, shared by local processes.
    _ownership: std::fs::File,
}

/// Access to one repository for the length of a request.
///
/// A managed handle holds the repository's shared read lease, so nobody deletes or evicts the
/// clone while it's in use. A handle that needs a mutation gives the lease up first (see
/// `Cache::refresh` and `Cache::ensure_commits`).
pub struct CacheHandle {
    entry: Arc<Entry>,
    lease: Option<locks::Held>,
    _local_guard: Option<OwnedMutexGuard<()>>,
    pub path: PathBuf,
    pub local: bool,
    pub mapping: Option<String>,
    repo_id: u64,
}

/// What a request would find for a managed repository right now.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RepoState {
    /// A published clone exists; reads can start. Specific commits may still be missing.
    Ready,
    /// No clone and no writer: electing a writer starts a cold clone.
    Absent,
    /// No published clone yet, and a writer in this or another process holds the write lock.
    WriterRunning,
}

impl Cache {
    /// Hosted mode: the root belongs to this process alone.
    pub async fn new(
        config: ServiceConfig,
        github: Arc<Github>,
        git: Arc<Git>,
    ) -> anyhow::Result<Arc<Self>> {
        Self::open(config, github, git, Ownership::Exclusive).await
    }

    pub async fn open(
        mut config: ServiceConfig,
        github: Arc<Github>,
        git: Arc<Git>,
        ownership: Ownership,
    ) -> anyhow::Result<Arc<Self>> {
        config.validate()?;
        let root = config.cache_root.clone();
        let (root, ownership, locks) = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
            let root = privacy::prepare_root(&root)?;
            let ownership = privacy::lock_root(&root, ownership)?;
            let locks = locks::Locks::new(&root)?;
            Ok((root, ownership, locks))
        })
        .await??;
        config.cache_root = root;
        let jobs = jobs::Jobs::new(config.limits.writer_jobs);
        let cache = Arc::new_cyclic(|me| Self {
            config,
            github,
            git,
            entries: std::sync::Mutex::new(HashMap::new()),
            locks,
            jobs,
            me: me.clone(),
            _ownership: ownership,
        });
        cache.sweep().await?;
        Ok(cache)
    }

    pub fn config(&self) -> &ServiceConfig {
        &self.config
    }

    fn repo_path(&self, id: u64) -> PathBuf {
        self.config.cache_root.join(id.to_string())
    }

    /// Registers an active repository, bounded by `max_repositories` per process.
    fn entry(&self, id: u64) -> Result<Arc<Entry>> {
        let mut entries = self.entries.lock().map_err(|_| Error::internal())?;
        // Prune unused entries so an unbounded stream of repository ids cannot grow memory.
        entries.retain(|_, entry| Arc::strong_count(entry) > 1);
        if entries.len() >= self.config.limits.max_repositories && !entries.contains_key(&id) {
            return Err(Error::limit("active repository limit exceeded"));
        }
        Ok(entries.entry(id).or_default().clone())
    }

    /// Opens a managed clone, starting or joining its cold clone when it is absent. Answers
    /// `preparing` when the clone isn't published within `prepare_wait`.
    // qual:allow(iosp) — the bounded retry must re-take the read lease after each writer run; a clone can be evicted between publication and reopening.
    pub async fn acquire(&self, repo: &Repository, source: Source) -> Result<CacheHandle> {
        if source == Source::Local && self.config.source_mode != SourceMode::ConfiguredLocal {
            return Err(Error::invalid("local sources disabled in github-only mode"));
        }
        let entry = self.entry(repo.id)?;
        if source == Source::Local {
            let guard = entry.checkout.clone().lock_owned().await;
            return self.local_handle(repo, entry, guard).await;
        }
        for _ in 0..policy::CACHE_ACQUIRE_ATTEMPTS {
            if let Some(handle) = self.open_ready(repo.id, entry.clone()).await? {
                return Ok(handle);
            }
            // Absent: no lease is held here, so waiting for the writer can't deadlock.
            self.prepare(repo, jobs::Work::Clone).await?;
            if let Some(handle) = self.open_ready(repo.id, entry.clone()).await? {
                return Ok(handle);
            }
        }
        Err(Error::unavailable())
    }

    /// Takes the read lease and validates the published clone; `None` when it is absent.
    // qual:allow(iosp) — the read lease must be held while the condemned marker, publication and binding are checked, in that order.
    async fn open_ready(&self, id: u64, entry: Arc<Entry>) -> Result<Option<CacheHandle>> {
        let lease = self.locks.read(id).await?;
        let path = self.repo_path(id);
        if self.locks.is_condemned(id)? {
            return Err(Error::limit("repository disk limit exceeded"));
        }
        if !layout::is_directory(&path).await? {
            return Ok(None);
        }
        if Self::binding(&path).await?.repo_id != id {
            return Err(Error::forbidden());
        }
        layout::touch_used(&path).await?;
        Ok(Some(CacheHandle {
            entry,
            lease: Some(lease),
            _local_guard: None,
            path,
            local: false,
            mapping: None,
            repo_id: id,
        }))
    }

    /// Reports whether a managed repository can be read now. Doesn't wait or take a lease.
    pub async fn probe(&self, id: u64) -> Result<RepoState> {
        if layout::is_directory(&self.repo_path(id)).await? && !self.locks.is_condemned(id)? {
            return Ok(RepoState::Ready);
        }
        match self.try_elect(id)? {
            Some(_) => Ok(RepoState::Absent),
            None => Ok(RepoState::WriterRunning),
        }
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs()
}

mod commits;
mod disk;
mod fetch;
mod heads;
mod jobs;
mod layout;
mod local;
mod locks;
mod privacy;
mod publication;
mod writer;
pub use local::normalize_origin;
pub use writer::WriteLease;

use crate::policy;
