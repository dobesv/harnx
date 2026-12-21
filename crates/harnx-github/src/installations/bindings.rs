// SPDX-License-Identifier: MIT OR Apache-2.0

use super::RepoContext;
use crate::limits;
use std::{
    collections::HashMap,
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

#[derive(Clone, Copy)]
struct Binding {
    installation: u64,
    expires: Instant,
}

#[derive(Default)]
struct BindingMaps {
    by_id: HashMap<u64, Binding>,
    /// Name hints keyed by lowercase `owner/name`. Only choose a token: access and
    /// identity are still proven by id on every request.
    by_name: HashMap<String, Binding>,
}

/// Positive-only repository → installation bindings with a fixed lifetime.
#[derive(Default)]
pub(crate) struct InstallationBindings {
    maps: Mutex<BindingMaps>,
}

fn name_key(owner: &str, name: &str) -> String {
    format!("{owner}/{name}").to_ascii_lowercase()
}

impl InstallationBindings {
    fn with_maps<R>(&self, f: impl FnOnce(&mut BindingMaps) -> R) -> R {
        // Every update is a single insert, remove or retain, so a poisoned map is consistent.
        f(&mut self.maps.lock().unwrap_or_else(PoisonError::into_inner))
    }

    pub(crate) fn lookup(&self, repo: RepoContext<'_>) -> Option<u64> {
        self.lookup_at(repo, Instant::now())
    }

    fn lookup_at(&self, repo: RepoContext<'_>, now: Instant) -> Option<u64> {
        self.with_maps(|maps| {
            let binding = match repo {
                RepoContext::ByName { owner, name } => maps.by_name.get(&name_key(owner, name)),
                RepoContext::ById(id) | RepoContext::Repository { id, .. } => maps.by_id.get(&id),
            };
            binding.filter(|b| b.expires > now).map(|b| b.installation)
        })
    }

    /// Bind a repository whose id and canonical name were just read, and checked, with
    /// `installation`'s token. This is the only way a name binding is published: an
    /// installation lookup alone never is.
    pub(crate) fn bind(&self, id: u64, owner: &str, name: &str, installation: u64) {
        self.bind_at(id, owner, name, installation, Instant::now());
    }

    /// Bind only the id: for an already-verified repository whose installation was looked
    /// up by id and whose token then read it. Its retained name isn't re-checked here.
    pub(crate) fn bind_id(&self, id: u64, installation: u64) {
        let now = Instant::now();
        self.with_maps(|maps| insert(&mut maps.by_id, id, installation, now));
    }

    fn bind_at(&self, id: u64, owner: &str, name: &str, installation: u64, now: Instant) {
        let key = name_key(owner, name);
        self.with_maps(|maps| {
            insert(&mut maps.by_id, id, installation, now);
            insert(&mut maps.by_name, key, installation, now);
        });
    }

    /// Drop `repo`'s binding if it still names `installation`, the one that just failed.
    /// Another request may already have re-bound the repository; that binding stays.
    pub(crate) fn forget(&self, repo: RepoContext<'_>, installation: u64) {
        self.with_maps(|maps| match repo {
            RepoContext::ByName { owner, name } => {
                remove_if_bound(&mut maps.by_name, name_key(owner, name), installation);
            }
            RepoContext::ById(id) => remove_if_bound(&mut maps.by_id, id, installation),
            RepoContext::Repository { id, owner, name } => {
                remove_if_bound(&mut maps.by_id, id, installation);
                remove_if_bound(&mut maps.by_name, name_key(owner, name), installation);
            }
        });
    }
}

fn remove_if_bound<K: std::hash::Hash + Eq>(
    map: &mut HashMap<K, Binding>,
    key: K,
    installation: u64,
) {
    if map
        .get(&key)
        .is_some_and(|binding| binding.installation == installation)
    {
        map.remove(&key);
    }
}

fn insert<K: std::hash::Hash + Eq>(
    map: &mut HashMap<K, Binding>,
    key: K,
    installation: u64,
    now: Instant,
) {
    // Updating an existing key never needs room; only a new key may evict.
    if !map.contains_key(&key) && map.len() >= limits::APP_INSTALLATION_CACHE_ENTRIES {
        map.retain(|_, binding| binding.expires > now);
        if map.len() >= limits::APP_INSTALLATION_CACHE_ENTRIES {
            // Still full of live bindings: drop a batch of the oldest so the scan isn't
            // repeated on every following insert.
            let mut expiries: Vec<Instant> = map.values().map(|b| b.expires).collect();
            let cutoff = expiries.len() / limits::APP_INSTALLATION_CACHE_EVICT_FRACTION;
            let (_, oldest_kept, _) = expiries.select_nth_unstable(cutoff);
            let oldest_kept = *oldest_kept;
            map.retain(|_, binding| binding.expires > oldest_kept);
        }
    }
    map.insert(
        key,
        Binding {
            installation,
            expires: now + Duration::from_secs(limits::APP_INSTALLATION_CACHE_SECONDS),
        },
    );
}

#[cfg(test)]
mod tests;
