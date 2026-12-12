// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::model::validate_path;

use super::local::{blob_id, hex, safe_parents, scan_local};
use super::{tree, Blob, Tree};
use crate::{
    config::Limits,
    error::{Error, Result},
    git::Git,
};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path};

#[cfg(unix)]
const EXECUTABLE_BITS: u32 = 0o111;

pub struct Worktree {
    pub tree: Tree,
    pub fingerprint: String,
}

/// Hash actual files, not mtimes or index state. Never writes an index or follows local symlinks.
pub async fn worktree(git: &Git, root: &Path, head: &str, limits: &Limits) -> Result<Worktree> {
    let tracked = tree(git, root, head, limits).await?;
    let paths = worktree_paths(git, root, &tracked, limits).await?;
    let mut scan = WorktreeScan::new(head, limits.max_worktree_bytes);
    for (path, mode) in paths {
        if let Some(blob) =
            read_worktree_blob(root, &path, &mode, tracked.get(&path), scan.remaining).await?
        {
            scan.record(path, blob)?;
        }
    }
    Ok(scan.finish())
}

async fn worktree_paths(
    git: &Git,
    root: &Path,
    tracked: &Tree,
    limits: &Limits,
) -> Result<BTreeMap<String, String>> {
    let untracked = git
        .run(
            Some(root),
            &[
                "ls-files",
                "--cached",
                "--others",
                "--exclude-standard",
                "-z",
                "--",
            ],
            None,
            None,
        )
        .await?
        .checked()?;
    let mut paths: BTreeMap<String, String> = tracked
        .iter()
        .map(|(path, blob)| (path.clone(), blob.mode.clone()))
        .collect();
    for path in untracked
        .stdout
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
    {
        let path = std::str::from_utf8(path).map_err(|_| Error::invalid("non-UTF-8 path"))?;
        validate_path(path)?;
        paths.entry(path.into()).or_insert_with(|| "100644".into());
    }
    if paths.len() > limits.max_tree_files {
        return Err(Error::limit("WORKTREE file count exceeded"));
    }
    Ok(paths)
}

async fn read_worktree_blob(
    root: &Path,
    path: &str,
    mode: &str,
    tracked: Option<&Blob>,
    remaining: u64,
) -> Result<Option<Blob>> {
    if mode == "160000" {
        return Ok(Some(tracked.ok_or_else(Error::internal)?.clone()));
    }
    if !safe_parents(root, path).await? {
        return Ok(None);
    }
    let absolute = root.join(path);
    let metadata = match tokio::fs::symlink_metadata(&absolute).await {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(Error::internal()),
    };
    if metadata.is_dir() {
        return Ok(None);
    }
    let blob = if metadata.file_type().is_symlink() {
        let target = tokio::fs::read_link(&absolute)
            .await
            .map_err(|_| Error::stale())?;
        let bytes = target
            .to_str()
            .ok_or_else(|| Error::invalid("non-UTF-8 symlink"))?
            .as_bytes();
        Blob {
            id: format!("worktree:{}", blob_id(bytes)),
            mode: "120000".into(),
            size: bytes.len() as u64,
            binary: false,
        }
    } else {
        #[cfg(unix)]
        let executable = {
            use std::os::unix::fs::PermissionsExt;
            metadata.permissions().mode() & EXECUTABLE_BITS != 0
        };
        #[cfg(not(unix))]
        let executable = mode == "100755";
        scan_local(
            root,
            path,
            if executable { "100755" } else { "100644" }.into(),
            remaining as usize,
        )
        .await?
    };
    Ok(Some(blob))
}

struct WorktreeScan {
    files: Tree,
    digest: Sha256,
    remaining: u64,
}
impl WorktreeScan {
    fn new(head: &str, remaining: u64) -> Self {
        let mut digest = Sha256::new();
        digest.update(head.as_bytes());
        Self {
            files: Tree::new(),
            digest,
            remaining,
        }
    }
    fn record(&mut self, path: String, blob: Blob) -> Result<()> {
        self.remaining = self
            .remaining
            .checked_sub(blob.size)
            .ok_or_else(|| Error::limit("WORKTREE scan byte limit exceeded"))?;
        fingerprint_blob(&mut self.digest, &path, &blob.mode, &blob.id);
        self.files.insert(path, blob);
        Ok(())
    }
    fn finish(self) -> Worktree {
        Worktree {
            tree: self.files,
            fingerprint: hex(&self.digest.finalize()),
        }
    }
}

fn fingerprint_blob(hash: &mut Sha256, path: &str, mode: &str, id: &str) {
    hash.update((path.len() as u64).to_be_bytes());
    hash.update(path.as_bytes());
    hash.update(mode.as_bytes());
    hash.update(id.as_bytes());
}

mod files;
pub use files::worktree_files;
