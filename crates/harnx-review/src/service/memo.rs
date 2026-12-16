// SPDX-License-Identifier: MIT OR Apache-2.0

//! Per-replica memo of verified managed committed comparisons.
//!
//! A file request re-proves object availability and provenance on every call
//! (`Cache::acquire`, `Cache::ensure_commits`), but the pinned merge-base check and the
//! whole-PR file listing depend only on the commit ids and this replica's fixed `Limits`.
//! Managed clones hold only objects the service fetched from verified GitHub tips or exact
//! commit proofs, so a rebuilt clone gives the same answer for the same ids. Configured-local
//! checkouts can be shallow or carry local git config/replace refs, so they never use the memo,
//! and worktree snapshots aren't keyed by commit ids at all.
//!
//! Callers consult the memo only after authorization and `ensure_commits` succeeded in the same
//! request, and insert only successful results. Errors are never cached.

use crate::model::{FileEntry, Snapshot};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

/// Most comparisons kept. Least recently used entries go first.
pub(crate) const MAX_COMPARISONS: usize = 64;
/// Most file entries kept across all comparisons: eight comparisons at the default 2,000-file
/// limit. A comparison larger than this is not memoized.
pub(crate) const MAX_FILE_ENTRIES: usize = 16_000;

/// `Limits` are fixed for a `Service`'s lifetime, so they aren't part of the key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CommittedKey {
    repo_id: u64,
    /// Base, head and merge-base commit ids.
    shas: [String; 3],
}
impl CommittedKey {
    pub(crate) fn new(repo_id: u64, snapshot: &Snapshot) -> Self {
        let shas = [
            &snapshot.base_sha,
            &snapshot.head_sha,
            &snapshot.merge_base_sha,
        ]
        .map(String::to_owned);
        Self { repo_id, shas }
    }
}

#[derive(Default)]
pub(crate) struct CommittedMemo {
    /// Oldest first. Linear scans are fine at this size and keep eviction order obvious.
    entries: Mutex<VecDeque<(CommittedKey, Arc<Vec<FileEntry>>)>>,
}
impl CommittedMemo {
    /// Files for a comparison whose merge base was verified for `base_sha...head_sha`.
    pub(crate) fn lookup(&self, key: &CommittedKey) -> Option<Arc<Vec<FileEntry>>> {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let index = entries.iter().position(|(k, _)| k == key)?;
        let entry = entries.remove(index)?;
        let files = entry.1.clone();
        entries.push_back(entry);
        Some(files)
    }

    /// Records a comparison after its merge base and file listing were computed successfully.
    pub(crate) fn record(&self, key: CommittedKey, files: Arc<Vec<FileEntry>>) {
        if files.len() > MAX_FILE_ENTRIES {
            return;
        }
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries.retain(|(k, _)| *k != key);
        entries.push_back((key, files));
        let mut total: usize = entries.iter().map(|(_, f)| f.len()).sum();
        while entries.len() > MAX_COMPARISONS || total > MAX_FILE_ENTRIES {
            let Some((_, evicted)) = entries.pop_front() else {
                break;
            };
            total -= evicted.len();
        }
    }

    #[cfg(test)]
    fn stored(&self) -> usize {
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(n: u64) -> CommittedKey {
        CommittedKey {
            repo_id: n,
            shas: ["a".repeat(40), "b".repeat(40), "c".repeat(40)],
        }
    }
    fn files(n: usize) -> Vec<FileEntry> {
        let entry = FileEntry {
            status: "added".into(),
            old_path: None,
            new_path: Some("a.txt".into()),
            old_id: None,
            new_id: Some("d".repeat(40)),
            old_mode: None,
            new_mode: Some("100644".into()),
            additions: Some(1),
            deletions: Some(0),
            binary: false,
            large: false,
        };
        vec![entry; n]
    }

    #[test]
    fn evicts_least_recently_used_beyond_comparison_bound() {
        let memo = CommittedMemo::default();
        for n in 0..MAX_COMPARISONS as u64 {
            memo.record(key(n), Arc::new(files(1)));
        }
        assert!(memo.lookup(&key(0)).is_some()); // now most recent
        memo.record(key(1000), Arc::new(files(1)));
        assert_eq!(memo.stored(), MAX_COMPARISONS);
        assert!(memo.lookup(&key(0)).is_some());
        assert!(memo.lookup(&key(1)).is_none());
    }

    #[test]
    fn bounds_total_file_entries_and_skips_oversized_comparisons() {
        let memo = CommittedMemo::default();
        let half = MAX_FILE_ENTRIES / 2;
        memo.record(key(1), Arc::new(files(half)));
        memo.record(key(2), Arc::new(files(half)));
        memo.record(key(3), Arc::new(files(1)));
        assert!(memo.lookup(&key(1)).is_none());
        assert_eq!(memo.lookup(&key(2)).unwrap().len(), half);
        memo.record(key(4), Arc::new(files(MAX_FILE_ENTRIES + 1)));
        assert!(memo.lookup(&key(4)).is_none());
        assert!(memo.lookup(&key(3)).is_some());
    }

    #[test]
    fn key_covers_the_repository_and_every_commit_id() {
        let memo = CommittedMemo::default();
        memo.record(key(1), Arc::new(files(1)));
        assert!(memo.lookup(&key(2)).is_none());
        let mut other = key(1);
        other.shas[2] = "e".repeat(40);
        assert!(memo.lookup(&other).is_none());
        let mut other = key(1);
        other.shas[0] = "e".repeat(40);
        assert!(memo.lookup(&other).is_none());
        let mut other = key(1);
        other.shas[1] = "e".repeat(40);
        assert!(memo.lookup(&other).is_none());
    }
}
