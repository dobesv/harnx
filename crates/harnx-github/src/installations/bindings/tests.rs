// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

fn name(n: usize) -> String {
    format!("repo-{n}")
}

fn by_name(name: &str) -> RepoContext<'_> {
    RepoContext::ByName {
        owner: "acme",
        name,
    }
}

#[test]
fn bindings_live_for_thirty_minutes() {
    let bindings = InstallationBindings::default();
    let start = Instant::now();
    bindings.bind_at(7, "acme", &name(7), 1, start);
    let ttl = Duration::from_secs(30 * 60);
    let before = start + ttl - Duration::from_secs(1);
    assert_eq!(bindings.lookup_at(RepoContext::ById(7), before), Some(1));
    assert_eq!(bindings.lookup_at(by_name(&name(7)), before), Some(1));
    assert_eq!(bindings.lookup_at(RepoContext::ById(7), start + ttl), None);
    assert_eq!(bindings.lookup_at(by_name(&name(7)), start + ttl), None);
}

#[test]
fn a_full_cache_drops_expired_bindings_before_live_ones() {
    let bindings = InstallationBindings::default();
    let start = Instant::now();
    let cap = limits::APP_INSTALLATION_CACHE_ENTRIES;
    let half = Duration::from_secs(20 * 60);
    for n in 0..cap {
        let at = if n < cap / 32 { start } else { start + half };
        bindings.bind_at(n as u64, "acme", &name(n), 1, at);
    }
    // Fewer than cap/16 entries have expired, so batch eviction would reach live ones.
    let later = start + Duration::from_secs(31 * 60);
    bindings.bind_at(cap as u64, "acme", &name(cap), 1, later);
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
    bindings.bind_at(7, "acme", &name(7), 2, now);
    let repo = RepoContext::Repository {
        id: 7,
        owner: "acme",
        name: "repo-7",
    };
    // A request that failed with installation 1 must not remove the newer binding.
    bindings.forget(repo, 1);
    assert_eq!(bindings.lookup_at(RepoContext::ById(7), now), Some(2));
    assert_eq!(bindings.lookup_at(by_name(&name(7)), now), Some(2));
    bindings.forget(repo, 2);
    assert_eq!(bindings.lookup_at(RepoContext::ById(7), now), None);
    assert_eq!(bindings.lookup_at(by_name(&name(7)), now), None);
}

#[test]
fn name_hints_ignore_case() {
    let bindings = InstallationBindings::default();
    let now = Instant::now();
    bindings.bind_at(7, "Acme", "Repo", 3, now);
    let lower = RepoContext::ByName {
        owner: "acme",
        name: "repo",
    };
    assert_eq!(bindings.lookup_at(lower, now), Some(3));
}

#[test]
fn a_full_cache_updates_existing_keys_in_place_and_evicts_oldest_for_new_ones() {
    let bindings = InstallationBindings::default();
    let start = Instant::now();
    let cap = limits::APP_INSTALLATION_CACHE_ENTRIES;
    for n in 0..cap {
        bindings.bind_at(
            n as u64,
            "acme",
            &name(n),
            1,
            start + Duration::from_millis(n as u64),
        );
    }
    let later = start + Duration::from_secs(1);
    // Re-binding a cached repository keeps every other entry.
    bindings.bind_at(5, "acme", &name(5), 2, later);
    let sizes = bindings.with_maps(|maps| (maps.by_id.len(), maps.by_name.len()));
    assert_eq!(sizes, (cap, cap));
    assert_eq!(bindings.lookup_at(RepoContext::ById(5), later), Some(2));

    // A new repository evicts a batch of the oldest bindings, not everything.
    bindings.bind_at(cap as u64, "acme", &name(cap), 1, later);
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
