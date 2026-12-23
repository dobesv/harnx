use super::{exhausted, internal_error, ranking, Budget, ErrorData, Path, PathBuf, Search};
use crate::server::{is_binary_content, search_entry, SearchEntry};
use ranking::Hit;
use rayon::prelude::*;
use std::fs::ReadDir;
use std::sync::atomic::{AtomicU64, Ordering};

const MAX_READERS: usize = 4;
const MAX_ENTRIES: usize = 100_000;
const MAX_PATH_BYTES: usize = 32 * 1024 * 1024;
const MAX_BYTES: u64 = 512 * 1024 * 1024;

fn candidates(
    root: ReadDir,
    include: Option<&glob::Pattern>,
    budget: &Budget,
) -> Result<Vec<PathBuf>, ErrorData> {
    let mut paths = Vec::new();
    let mut pending = Vec::new();
    let mut entries = 0;
    let mut bytes = 0;
    let mut next = Some(root);
    while let Some(dir) = next.take() {
        for entry in dir {
            budget.check()?;
            entries += 1;
            if entries > MAX_ENTRIES {
                return Err(exhausted("100,000 directory entries"));
            }
            let (path, queue) = match search_entry(entry, include) {
                Some(SearchEntry::Dir(path)) => (path, &mut pending),
                Some(SearchEntry::File(path)) => (path, &mut paths),
                None => continue,
            };
            bytes += path.as_os_str().len();
            if bytes > MAX_PATH_BYTES {
                return Err(exhausted("32 MiB of paths"));
            }
            queue.push(path);
        }
        next = next_directory(&mut pending, budget)?;
    }
    Ok(paths)
}

fn next_directory(
    pending: &mut Vec<PathBuf>,
    budget: &Budget,
) -> Result<Option<ReadDir>, ErrorData> {
    while let Some(path) = pending.pop() {
        budget.check()?;
        if path.canonicalize().is_ok_and(|resolved| resolved == path) {
            if let Ok(dir) = std::fs::read_dir(path) {
                return Ok(Some(dir));
            }
        }
    }
    Ok(None)
}

fn read_file(path: &Path) -> Option<Vec<u8>> {
    // A directory or file might have been replaced by a symlink since the walk.
    if path.canonicalize().ok()? != path {
        return None;
    }
    crate::server::search_input::read_regular(path).ok()
}

impl Search {
    pub(super) fn scan(
        &self,
        dir: ReadDir,
        include: Option<&glob::Pattern>,
    ) -> Result<Vec<ranking::Document>, ErrorData> {
        let paths = candidates(dir, include, &self.budget)?;
        let bytes = AtomicU64::new(0);
        let threads = std::thread::available_parallelism()
            .map_or(1, usize::from)
            .min(MAX_READERS);
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .map_err(|err| internal_error(format!("cannot start ranked search: {err}")))?;
        pool.install(|| {
            paths
                .into_par_iter()
                .map(|path| self.scan_file(&path, &bytes))
                .filter_map(Result::transpose)
                .collect()
        })
    }

    fn scan_file(
        &self,
        path: &Path,
        bytes: &AtomicU64,
    ) -> Result<Option<ranking::Document>, ErrorData> {
        self.budget.check()?;
        let Some(content) = read_file(path) else {
            return Ok(None);
        };
        let len = content.len() as u64;
        if bytes.fetch_add(len, Ordering::Relaxed) + len > MAX_BYTES {
            return Err(exhausted("512 MiB of file contents"));
        }
        if is_binary_content(&content) {
            return Ok(None);
        }
        let relative = path
            .strip_prefix(&self.path)
            .map_err(|_| internal_error("invalid search path"))?;
        Ok(Some(self.query.scan(relative, &content)))
    }

    pub(super) fn reopen(&self, hit: &Hit) -> Result<Vec<u8>, ErrorData> {
        let path = self.path.join(&hit.path);
        if !self.allowlist.contains_read(&path) {
            return Err(internal_error("ranked search path is no longer allowed"));
        }
        read_file(&path)
            .filter(|bytes| ranking::fingerprint(bytes) == hit.fingerprint)
            .ok_or_else(|| {
                internal_error(format!(
                    "'{}' changed during ranked search. Retry the search.",
                    hit.path.display()
                ))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Arc, CancellationToken, Instant, Query, ResolvedAllowlist, TIME_LIMIT};
    use super::*;
    use serde_json::json;

    #[test]
    fn ranked_scan_rejects_changed_content_and_exhausted_budgets() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().canonicalize().unwrap();
        let mut allowlist = ResolvedAllowlist::new();
        allowlist.insert_read(&path);
        let mut search = Search {
            query: Query::new("needle", true).unwrap(),
            params: serde_json::from_value(json!({"pattern":"needle","mode":"ranked"})).unwrap(),
            path: path.clone(),
            allowlist: Arc::new(allowlist),
            budget: Budget {
                cancelled: CancellationToken::new(),
                deadline: Instant::now() + TIME_LIMIT,
            },
        };
        let file = path.join("live");
        std::fs::write(&file, "needle").unwrap();
        let docs = search
            .scan(std::fs::read_dir(&path).unwrap(), None)
            .unwrap();
        let selection = ranking::select(docs, 1);
        let hit = &selection.hits[0];
        assert_eq!(search.reopen(hit).unwrap(), b"needle");
        std::fs::write(&file, "moved\nneedle").unwrap();
        assert!(search.reopen(hit).is_err());
        assert!(search.scan_file(&file, &AtomicU64::new(MAX_BYTES)).is_err());
        search.budget.deadline = Instant::now();
        assert!(search
            .scan(std::fs::read_dir(&path).unwrap(), None)
            .is_err());
    }
}
