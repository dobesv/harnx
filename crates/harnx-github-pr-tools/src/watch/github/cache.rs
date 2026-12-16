// SPDX-License-Identifier: MIT OR Apache-2.0

//! Response reuse: the per-wake tick memo and the bounded in-process ETag/body LRU.

use super::read::ReadError;
use harnx_github::Bucket;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, PoisonError},
};

/// Most pages kept in the ETag cache.
const MAX_ENTRIES: usize = 1024;
/// Most body bytes kept in the ETag cache.
const MAX_BYTES: usize = 64 * 1024 * 1024;

/// One cacheable request. Every request sends the same `Accept` header, so bucket and
/// URL identify it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct PageKey {
    pub bucket: Bucket,
    pub url: String,
}

pub(super) type Body = Arc<Vec<u8>>;

/// Responses of one poller wake. Each (bucket, URL) is requested at most once per wake,
/// so due watches on the same pull request share responses. Create one per wake.
///
/// The memo holds at most `MAX_BYTES` (the ETag cache's budget), counting each entry's
/// URL, allocation and a fixed overhead. The first response that doesn't fit turns the
/// memo off for the rest of the wake and drops what it held: sharing some pages of a
/// list but not others would let a later watch join an earlier page 1 with a newer
/// page 2. Past that point every fetch sends its own requests, mostly 304s from the
/// ETag cache, which GitHub doesn't count against the rate limit.
#[derive(Debug, Default)]
pub struct Tick {
    memo: Mutex<Memo>,
}

/// Bookkeeping charged per memo entry on top of its URL and body.
const ENTRY_OVERHEAD: usize = 128;

#[derive(Debug, Default)]
struct Memo {
    results: HashMap<PageKey, Result<Body, ReadError>>,
    bytes: usize,
    /// A response didn't fit; nothing is shared for the rest of the wake.
    off: bool,
}

impl Tick {
    pub(super) fn recall(&self, key: &PageKey) -> Option<Result<Body, ReadError>> {
        let memo = self.memo.lock().unwrap_or_else(PoisonError::into_inner);
        memo.results.get(key).cloned()
    }

    /// Remember `result`, except a 401 (the retry with a fresh token must reach GitHub).
    /// A result that would take the memo over its budget turns the memo off.
    pub(super) fn remember(&self, key: PageKey, result: &Result<Body, ReadError>) {
        let mut memo = self.memo.lock().unwrap_or_else(PoisonError::into_inner);
        if memo.off || matches!(result, Err(ReadError::Unauthorized)) {
            return;
        }
        let size = cost(&key, result);
        let old = memo.results.get(&key).map_or(0, |old| cost(&key, old));
        let bytes = memo.bytes.saturating_sub(old).saturating_add(size);
        if bytes > MAX_BYTES {
            memo.off = true;
            memo.results = HashMap::new();
            memo.bytes = 0;
            return;
        }
        memo.bytes = bytes;
        memo.results.insert(key, result.clone());
    }
}

fn cost(key: &PageKey, result: &Result<Body, ReadError>) -> usize {
    let body = result.as_ref().map_or(0, |body| body.capacity());
    ENTRY_OVERHEAD + key.url.len() + body
}

#[derive(Debug)]
struct Cached {
    etag: String,
    body: Body,
    last_used: u64,
}

#[derive(Debug, Default)]
struct Lru {
    entries: HashMap<PageKey, Cached>,
    bytes: usize,
    clock: u64,
}

/// ETags and bodies across wakes, bounded by entry count and bytes, least recently
/// used evicted first. Not persisted.
#[derive(Debug, Default)]
pub(super) struct EtagCache {
    lru: Mutex<Lru>,
}

impl EtagCache {
    pub(super) fn lookup(&self, key: &PageKey) -> Option<(String, Body)> {
        let mut lru = self.lru.lock().unwrap_or_else(PoisonError::into_inner);
        lru.clock += 1;
        let now = lru.clock;
        let cached = lru.entries.get_mut(key)?;
        cached.last_used = now;
        Some((cached.etag.clone(), cached.body.clone()))
    }

    pub(super) fn store(&self, key: PageKey, etag: String, body: Body) {
        let mut lru = self.lru.lock().unwrap_or_else(PoisonError::into_inner);
        lru.clock += 1;
        let last_used = lru.clock;
        lru.bytes += body.len();
        let old = lru.entries.insert(
            key,
            Cached {
                etag,
                body,
                last_used,
            },
        );
        lru.bytes -= old.map_or(0, |old| old.body.len());
        while lru.entries.len() > MAX_ENTRIES || lru.bytes > MAX_BYTES {
            let Some(oldest) = lru
                .entries
                .iter()
                .min_by_key(|(_, cached)| cached.last_used)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            let removed = lru.entries.remove(&oldest).map_or(0, |c| c.body.len());
            lru.bytes -= removed;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(n: usize) -> PageKey {
        PageKey {
            bucket: Bucket::Token,
            url: format!("https://api.github.com/{n}"),
        }
    }

    #[test]
    fn tick_memo_turns_off_at_the_byte_budget() {
        let tick = Tick::default();
        // One shared allocation, counted once per remembered page.
        let body: Body = Arc::new(vec![0; MAX_BYTES / 4 - 1024]);
        for n in 0..4 {
            tick.remember(key(n), &Ok(body.clone()));
        }
        assert!((0..4).all(|n| tick.recall(&key(n)).is_some()));
        // Errors are shared too; a 401 never is.
        tick.remember(key(5), &Err(ReadError::NotFound));
        assert_eq!(tick.recall(&key(5)), Some(Err(ReadError::NotFound)));
        tick.remember(key(6), &Err(ReadError::Unauthorized));
        assert_eq!(tick.recall(&key(6)), None);
        // Replacing an entry charges only the difference.
        tick.remember(key(0), &Ok(body.clone()));
        assert!(tick.recall(&key(0)).is_some());

        // The first page that doesn't fit drops every page, so no later watch can
        // join a remembered page with a fresh one.
        tick.remember(key(7), &Ok(body.clone()));
        assert!((0..8).all(|n| tick.recall(&key(n)).is_none()));
        tick.remember(key(8), &Err(ReadError::NotFound));
        assert_eq!(tick.recall(&key(8)), None);
    }

    #[test]
    fn tick_memo_charges_allocation_not_length() {
        let tick = Tick::default();
        let mut spare = Vec::with_capacity(MAX_BYTES);
        spare.push(0u8);
        tick.remember(key(0), &Ok(Arc::new(spare)));
        assert_eq!(tick.recall(&key(0)), None);
    }
}
