// SPDX-License-Identifier: MIT OR Apache-2.0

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
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ObjectProvenance {
    VerifiedGithubHeads,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    provenance: ObjectProvenance,
    repo_id: u64,
    last_used: u64,
    last_fetch: u64,
}
#[derive(Default)]
struct Entry {
    last_fetch: u64,
}

pub struct Cache {
    config: ServiceConfig,
    github: Arc<Github>,
    git: Arc<Git>,
    entries: Mutex<HashMap<u64, Arc<Mutex<Entry>>>>,
    maintenance: Mutex<()>,
    // OS lock releases on crashes; cache volumes must not be shared across replicas.
    _ownership: std::fs::File,
}

pub struct CacheHandle {
    _guard: OwnedMutexGuard<Entry>,
    pub path: PathBuf,
    pub local: bool,
    pub mapping: Option<String>,
    repo_id: u64,
}

impl Cache {
    pub async fn new(
        config: ServiceConfig,
        github: Arc<Github>,
        git: Arc<Git>,
    ) -> anyhow::Result<Arc<Self>> {
        Self::open(config, github, git, None).await
    }

    /// Opens the cache at `config.cache_root`. Pass the live local-mode instance claim for that
    /// root, if any: borrowing it keeps the parent lock held until this cache owns the root, and
    /// only then may the root be a managed instance directory, which [`Self::new`] refuses.
    pub(crate) async fn open(
        mut config: ServiceConfig,
        github: Arc<Github>,
        git: Arc<Git>,
        claim: Option<&instances::InstanceClaim>,
    ) -> anyhow::Result<Arc<Self>> {
        config.validate()?;
        let root = config.cache_root.clone();
        let claimed = claim.map(|claim| claim.root().to_owned());
        let (root, ownership) = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
            let root = privacy::prepare_root(&root)?;
            // Only the live claim for exactly this root may use a generated instance root: it
            // holds the parent lock that scavenging honors.
            if claimed.as_deref() != Some(root.as_path()) {
                instances::ensure_not_managed(&root)?;
            }
            let ownership = privacy::lock_root(&root)?;
            Ok((root, ownership))
        })
        .await??;
        config.cache_root = root;
        let cache = Arc::new(Self {
            config,
            github,
            git,
            entries: Mutex::new(HashMap::new()),
            maintenance: Mutex::new(()),
            _ownership: ownership,
        });
        cache.sweep().await?;
        Ok(cache)
    }

    pub fn config(&self) -> &ServiceConfig {
        &self.config
    }

    // qual:allow(iosp) — Register the active handle before inspecting/publishing its clone; splitting source/cache branches obscures the guard lifetime that excludes eviction.
    pub async fn acquire(&self, repo: &Repository, source: Source) -> Result<CacheHandle> {
        if source == Source::Local && self.config.source_mode != SourceMode::ConfiguredLocal {
            return Err(Error::invalid("local sources disabled in github-only mode"));
        }
        let entry = {
            let mut entries = self.entries.lock().await;
            // Prune unused locks so an unbounded stream of repository ids cannot grow memory.
            entries.retain(|_, entry| Arc::strong_count(entry) > 1 || entry.try_lock().is_err());
            if entries.len() >= self.config.limits.max_repositories
                && !entries.contains_key(&repo.id)
            {
                return Err(Error::limit("active repository limit exceeded"));
            }
            entries.entry(repo.id).or_default().clone()
        };
        let guard = entry.lock_owned().await;
        if source == Source::Local {
            return self.local_handle(repo, guard).await;
        }
        let path = self.config.cache_root.join(repo.id.to_string());
        let mut handle = CacheHandle {
            _guard: guard,
            path,
            local: false,
            mapping: None,
            repo_id: repo.id,
        };
        if tokio::fs::try_exists(&handle.path)
            .await
            .map_err(|_| Error::internal())?
        {
            let binding = Self::binding(&handle.path).await?;
            if binding.repo_id != repo.id {
                return Err(Error::forbidden());
            }
            handle._guard.last_fetch = binding.last_fetch;
        } else {
            handle._guard.last_fetch = self.publish_clone(repo, &handle.path).await?;
        }
        Self::touch(&handle).await?;
        Ok(handle)
    }
    async fn publish_clone(&self, repo: &Repository, destination: &std::path::Path) -> Result<u64> {
        let _maintenance = self.maintenance.lock().await;
        self.reserve(repo.id).await?;
        let temp = tempfile::Builder::new()
            .prefix(".clone-")
            .tempdir_in(&self.config.cache_root)
            .map_err(|_| Error::internal())?;
        let temp_path = temp.path();
        self.git
            .run(
                None,
                &[
                    "init",
                    "--bare",
                    "--template=",
                    temp_path.to_str().ok_or_else(Error::internal)?,
                ],
                None,
                None,
            )
            .await?
            .checked()?;
        let heads = self.head_inventory(repo).await?;
        self.fetch_heads(temp_path, repo, &heads, true).await?;
        let binding = Binding {
            provenance: ObjectProvenance::VerifiedGithubHeads,
            repo_id: repo.id,
            last_used: now(),
            last_fetch: now(),
        };
        write_binding(temp_path, &binding).await?;
        self.check_size(temp_path).await?;
        tokio::fs::rename(temp_path, destination)
            .await
            .map_err(|_| Error::internal())?;
        Ok(binding.last_fetch)
    }
}

mod disk;
mod fetch;
mod heads;
pub mod instances;
mod privacy;
mod update;
use disk::write_binding;
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs()
}

mod local;
pub use local::normalize_origin;
