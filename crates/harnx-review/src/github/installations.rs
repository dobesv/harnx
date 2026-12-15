// SPDX-License-Identifier: MIT OR Apache-2.0

//! Per-repository GitHub App installation lookup.
//!
//! Without a configured installation id, each repository's installation is looked up
//! with the App JWT. Bindings are positive-only and expire; a miss is never cached, so
//! a newly installed repository works on the next request.

use super::{
    credentials::{app_jwt, CachedToken},
    transport, Github, Secret,
};
use crate::{
    error::{Error, Result},
    model::{RepoName, Repository},
    policy,
};
use reqwest::{Method, StatusCode};
use serde::Deserialize;
use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

/// The repository a backend credential is for. A supplied user token, a PAT backend and
/// an App with a configured installation id ignore it.
#[derive(Clone, Copy, Debug)]
pub enum RepoContext<'a> {
    /// Name-first flows. Resolved with the documented `/repos/{owner}/{repo}/installation`.
    ByName(&'a RepoName),
    /// Immutable-id flows. Served from the binding cache, else `/repositories/{id}/installation`.
    ById(u64),
    /// A repository already verified by id and name; resolved like `ById`.
    Repository(&'a Repository),
}

/// A backend or supplied credential, and where it came from.
#[derive(Clone)]
pub(crate) struct Credential {
    secret: Secret,
    installation: Option<u64>,
    source: Source,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    /// A browser user's token or a PAT file: nothing to evict or re-resolve.
    Plain,
    /// Configured `--github-installation-id`.
    Fixed,
    /// Looked up for this repository; `cached` when the binding came from the cache.
    Resolved { cached: bool },
}

impl Credential {
    pub(super) fn plain(secret: Secret) -> Self {
        Self {
            secret,
            installation: None,
            source: Source::Plain,
        }
    }
    pub(super) fn fixed(secret: Secret, installation: u64) -> Self {
        Self {
            secret,
            installation: Some(installation),
            source: Source::Fixed,
        }
    }
    pub(super) fn resolved(secret: Secret, installation: u64, cached: bool) -> Self {
        Self {
            secret,
            installation: Some(installation),
            source: Source::Resolved { cached },
        }
    }
    pub(crate) fn secret(&self) -> &Secret {
        &self.secret
    }
    pub(super) fn installation(&self) -> Option<u64> {
        self.installation
    }
    /// Installation looked up for this repository, which the caller may bind to a verified id.
    pub(super) fn resolved_installation(&self) -> Option<u64> {
        match self.source {
            Source::Resolved { .. } => self.installation,
            _ => None,
        }
    }
    /// Installation just looked up (not from the cache) for this repository.
    fn fresh_installation(&self) -> Option<u64> {
        match self.source {
            Source::Resolved { cached: false } => self.installation,
            _ => None,
        }
    }
    /// Installation from a cached binding, which may be stale (transfer, uninstall); a
    /// fresh lookup is not retried.
    pub(super) fn cached_installation(&self) -> Option<u64> {
        match self.source {
            Source::Resolved { cached: true } => self.installation,
            _ => None,
        }
    }
}

type TokenSlot = Arc<tokio::sync::Mutex<Option<CachedToken>>>;

/// One slot per installation id. Holding the slot's lock while minting makes concurrent
/// refreshes of the same installation share one request.
#[derive(Default)]
pub(super) struct TokenSlots {
    slots: Mutex<HashMap<u64, TokenSlot>>,
}

impl TokenSlots {
    pub(super) fn slot(&self, installation: u64) -> TokenSlot {
        // A panic while holding this lock can't leave the map half-updated.
        let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        if !slots.contains_key(&installation) && slots.len() >= policy::APP_TOKEN_SLOTS {
            prune_idle_slots(&mut slots);
        }
        slots.entry(installation).or_default().clone()
    }
}

/// Drop slots nobody holds whose token would be re-minted anyway. A slot that's cloned
/// elsewhere (or locked, which implies a clone) is kept so single-flight minting holds;
/// the map lock stops new clones while this runs. Once the map reaches the prune threshold,
/// insertion reclaims slots with no holder and no reusable token (missing or inside the
/// refresh window). Insertion proceeds even if no slots are reclaimed.
fn prune_idle_slots(slots: &mut HashMap<u64, TokenSlot>) {
    let usable_after =
        chrono::Utc::now() + chrono::Duration::seconds(policy::APP_TOKEN_REFRESH_SECONDS);
    slots.retain(|_, slot| {
        Arc::strong_count(slot) > 1
            || slot.try_lock().map_or(true, |cached| {
                cached
                    .as_ref()
                    .is_some_and(|token| token.expires > usable_after)
            })
    });
}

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
pub(super) struct InstallationBindings {
    maps: Mutex<BindingMaps>,
}

fn name_key(name: &RepoName) -> String {
    name.full_name().to_ascii_lowercase()
}

impl InstallationBindings {
    fn with_maps<R>(&self, f: impl FnOnce(&mut BindingMaps) -> R) -> R {
        // Every update is a single insert, remove or retain, so a poisoned map is consistent.
        f(&mut self.maps.lock().unwrap_or_else(PoisonError::into_inner))
    }

    pub(super) fn lookup(&self, repo: RepoContext<'_>) -> Option<u64> {
        self.lookup_at(repo, Instant::now())
    }

    fn lookup_at(&self, repo: RepoContext<'_>, now: Instant) -> Option<u64> {
        self.with_maps(|maps| {
            let binding = match repo {
                RepoContext::ByName(name) => maps.by_name.get(&name_key(name)),
                RepoContext::ById(id) => maps.by_id.get(&id),
                RepoContext::Repository(repo) => maps.by_id.get(&repo.id),
            };
            binding.filter(|b| b.expires > now).map(|b| b.installation)
        })
    }

    /// Bind a repository whose id and canonical name were just read, and checked, with
    /// `installation`'s token. This is the only way a binding is published: an
    /// installation lookup alone never is.
    pub(super) fn bind(&self, id: u64, name: &RepoName, installation: u64) {
        self.bind_at(id, name, installation, Instant::now());
    }

    /// Bind only the id: for an already-verified repository whose installation was looked
    /// up by id and whose token then read it. Its retained name isn't re-checked here.
    fn bind_id(&self, id: u64, installation: u64) {
        let now = Instant::now();
        self.with_maps(|maps| insert(&mut maps.by_id, id, installation, now));
    }

    fn bind_at(&self, id: u64, name: &RepoName, installation: u64, now: Instant) {
        let key = name_key(name);
        self.with_maps(|maps| {
            insert(&mut maps.by_id, id, installation, now);
            insert(&mut maps.by_name, key, installation, now);
        });
    }

    /// Drop `repo`'s binding if it still names `installation`, the one that just failed.
    /// Another request may already have re-bound the repository; that binding stays.
    pub(super) fn forget(&self, repo: RepoContext<'_>, installation: u64) {
        self.with_maps(|maps| match repo {
            RepoContext::ByName(name) => {
                remove_if_bound(&mut maps.by_name, name_key(name), installation);
            }
            RepoContext::ById(id) => remove_if_bound(&mut maps.by_id, id, installation),
            RepoContext::Repository(repo) => {
                remove_if_bound(&mut maps.by_id, repo.id, installation);
                remove_if_bound(&mut maps.by_name, name_key(&repo.name), installation);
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
    if !map.contains_key(&key) && map.len() >= policy::APP_INSTALLATION_CACHE_ENTRIES {
        map.retain(|_, binding| binding.expires > now);
        if map.len() >= policy::APP_INSTALLATION_CACHE_ENTRIES {
            // Still full of live bindings: drop a batch of the oldest so the scan isn't
            // repeated on every following insert.
            let mut expiries: Vec<Instant> = map.values().map(|b| b.expires).collect();
            let cutoff = expiries.len() / policy::APP_INSTALLATION_CACHE_EVICT_FRACTION;
            let (_, oldest_kept, _) = expiries.select_nth_unstable(cutoff);
            let oldest_kept = *oldest_kept;
            map.retain(|_, binding| binding.expires > oldest_kept);
        }
    }
    map.insert(
        key,
        Binding {
            installation,
            expires: now + Duration::from_secs(policy::APP_INSTALLATION_CACHE_SECONDS),
        },
    );
}

impl Github {
    /// Returns the installation for `repo` and whether it came from the cache.
    pub(super) async fn resolve_installation(
        &self,
        app_id: &str,
        private_key_file: &Path,
        repo: RepoContext<'_>,
    ) -> Result<(u64, bool)> {
        if let Some(installation) = self.installations.lookup(repo) {
            return Ok((installation, true));
        }
        let jwt = app_jwt(app_id, private_key_file).await?;
        let installation = match repo {
            RepoContext::ByName(name) => {
                let url = self.api_url(&["repos", &name.owner, &name.name, "installation"]);
                self.installation_lookup(url, &jwt).await?
            }
            RepoContext::ById(id) => self.installation_for_repository_id(id, &jwt).await?,
            RepoContext::Repository(repo) => {
                self.installation_for_repository_id(repo.id, &jwt).await?
            }
        };
        // Only a candidate: callers bind it after its token has read and checked the repository.
        Ok((installation, false))
    }

    /// A repository-scoped operation succeeded with `credential`: publish the id binding
    /// for a verified repository whose installation was just looked up by id.
    pub(crate) fn confirm_credential(&self, credential: &Credential, repo: RepoContext<'_>) {
        if let (Some(installation), RepoContext::Repository(repo)) =
            (credential.fresh_installation(), repo)
        {
            self.installations.bind_id(repo.id, installation);
        }
    }

    /// Id-only lookup. `GET /repositories/{id}/installation` is undocumented (go-github,
    /// octokit.net and octocrab use it); keep every use behind this function so it's
    /// easy to replace if GitHub removes it.
    async fn installation_for_repository_id(&self, id: u64, jwt: &str) -> Result<u64> {
        let url = self.api_url(&["repositories", &id.to_string(), "installation"]);
        self.installation_lookup(url, jwt).await
    }

    async fn installation_lookup(&self, url: url::Url, jwt: &str) -> Result<u64> {
        #[derive(Deserialize)]
        struct Installation {
            id: u64,
        }
        let (status, bytes) = self.send(Method::GET, url.clone(), jwt, None).await?;
        match status {
            StatusCode::OK => {
                let found: Installation =
                    serde_json::from_slice(&bytes).map_err(|_| Error::upstream())?;
                if found.id == 0 {
                    return Err(Error::upstream());
                }
                Ok(found.id)
            }
            // Not installed on this repository, or no such repository: same answer as
            // a metadata lookup the backend can't see.
            StatusCode::NOT_FOUND => Err(transport::repository_not_found()),
            // An App JWT that GitHub rejects is a deployment problem, not a user's.
            _ => Err(Error::upstream()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(n: usize) -> RepoName {
        RepoName::new("acme", &format!("repo-{n}")).unwrap()
    }

    #[test]
    fn bindings_live_for_thirty_minutes() {
        let bindings = InstallationBindings::default();
        let start = Instant::now();
        bindings.bind_at(7, &name(7), 1, start);
        let ttl = Duration::from_secs(30 * 60);
        let before = start + ttl - Duration::from_secs(1);
        assert_eq!(bindings.lookup_at(RepoContext::ById(7), before), Some(1));
        assert_eq!(
            bindings.lookup_at(RepoContext::ByName(&name(7)), before),
            Some(1)
        );
        assert_eq!(bindings.lookup_at(RepoContext::ById(7), start + ttl), None);
        assert_eq!(
            bindings.lookup_at(RepoContext::ByName(&name(7)), start + ttl),
            None
        );
    }

    #[test]
    fn a_full_cache_drops_expired_bindings_before_live_ones() {
        let bindings = InstallationBindings::default();
        let start = Instant::now();
        let cap = policy::APP_INSTALLATION_CACHE_ENTRIES;
        let half = Duration::from_secs(20 * 60);
        for n in 0..cap {
            let at = if n < cap / 32 { start } else { start + half };
            bindings.bind_at(n as u64, &name(n), 1, at);
        }
        // Fewer than cap/16 entries have expired, so batch eviction would reach live ones.
        let later = start + Duration::from_secs(31 * 60);
        bindings.bind_at(cap as u64, &name(cap), 1, later);
        let ids = bindings.with_maps(|maps| maps.by_id.len());
        assert_eq!(
            ids,
            cap - cap / 32 + 1,
            "only expired bindings were dropped"
        );
        assert_eq!(
            bindings.lookup_at(RepoContext::ById(cap as u64 / 2), later),
            Some(1)
        );
    }

    #[test]
    fn forget_keeps_a_binding_another_request_already_replaced() {
        let bindings = InstallationBindings::default();
        let now = Instant::now();
        bindings.bind_at(7, &name(7), 2, now);
        let repo = Repository {
            id: 7,
            name: name(7),
            default_branch: "main".into(),
        };
        // A request that failed with installation 1 must not remove the newer binding.
        bindings.forget(RepoContext::Repository(&repo), 1);
        assert_eq!(bindings.lookup_at(RepoContext::ById(7), now), Some(2));
        assert_eq!(
            bindings.lookup_at(RepoContext::ByName(&name(7)), now),
            Some(2)
        );
        bindings.forget(RepoContext::Repository(&repo), 2);
        assert_eq!(bindings.lookup_at(RepoContext::ById(7), now), None);
        assert_eq!(bindings.lookup_at(RepoContext::ByName(&name(7)), now), None);
    }

    fn token(expires_in: chrono::Duration) -> Option<CachedToken> {
        Some(CachedToken {
            value: Secret::new("ghs_test".into()).unwrap(),
            expires: chrono::Utc::now() + expires_in,
        })
    }

    #[test]
    fn a_full_token_map_drops_idle_slots_with_expired_tokens() {
        let slots = TokenSlots::default();
        let cap = policy::APP_TOKEN_SLOTS as u64;
        for installation in 0..cap {
            let expires_in = match installation {
                1 => chrono::Duration::hours(1),
                // Inside the refresh window: would be re-minted, so it's idle too.
                2 => chrono::Duration::minutes(1),
                _ => chrono::Duration::hours(-1),
            };
            *slots.slot(installation).try_lock().unwrap() = token(expires_in);
        }
        let in_use = slots.slot(0);
        *slots.slot(3).try_lock().unwrap() = None;

        slots.slot(cap);
        let mut kept: Vec<u64> = slots.slots.lock().unwrap().keys().copied().collect();
        kept.sort_unstable();
        assert_eq!(kept, [0, 1, cap], "kept the held slot and the live token");
        drop(in_use);
    }

    #[test]
    fn name_hints_ignore_case() {
        let bindings = InstallationBindings::default();
        let now = Instant::now();
        bindings.bind_at(7, &RepoName::new("Acme", "Repo").unwrap(), 3, now);
        let lower = RepoName::new("acme", "repo").unwrap();
        assert_eq!(
            bindings.lookup_at(RepoContext::ByName(&lower), now),
            Some(3)
        );
    }

    #[test]
    fn a_full_cache_updates_existing_keys_in_place_and_evicts_oldest_for_new_ones() {
        let bindings = InstallationBindings::default();
        let start = Instant::now();
        let cap = policy::APP_INSTALLATION_CACHE_ENTRIES;
        for n in 0..cap {
            bindings.bind_at(
                n as u64,
                &name(n),
                1,
                start + Duration::from_millis(n as u64),
            );
        }
        let later = start + Duration::from_secs(1);
        // Re-binding a cached repository keeps every other entry.
        bindings.bind_at(5, &name(5), 2, later);
        let sizes = bindings.with_maps(|maps| (maps.by_id.len(), maps.by_name.len()));
        assert_eq!(sizes, (cap, cap));
        assert_eq!(bindings.lookup_at(RepoContext::ById(5), later), Some(2));

        // A new repository evicts a batch of the oldest bindings, not everything.
        bindings.bind_at(cap as u64, &name(cap), 1, later);
        let (ids, _) = bindings.with_maps(|maps| (maps.by_id.len(), maps.by_name.len()));
        assert!(ids < cap && ids > cap / 2, "kept {ids} of {cap}");
        assert_eq!(bindings.lookup_at(RepoContext::ById(0), later), None);
        assert_eq!(bindings.lookup_at(RepoContext::ById(5), later), Some(2));
        assert_eq!(
            bindings.lookup_at(RepoContext::ById(cap as u64), later),
            Some(1)
        );
        assert_eq!(
            bindings.lookup_at(RepoContext::ById(cap as u64 - 1), later),
            Some(1)
        );
    }
}
