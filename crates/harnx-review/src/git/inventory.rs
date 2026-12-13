// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::{
    error::{Error, Result},
    policy,
};
use std::path::{Path, PathBuf};

/// Files can disappear during atomic Git/sidecar renames; inventory never follows links.
// qual:allow(iosp) — Traversal must interleave live metadata reads with quota-dependent early exit and atomic-rename recovery.
pub async fn directory_bytes(root: &Path, cap: u64) -> Result<u64> {
    let Some(metadata) = live_metadata(root).await? else {
        return Ok(0);
    };
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Ok(0);
    }
    let mut inventory = DirectoryInventory {
        total: 0,
        cap,
        pending: vec![root.to_path_buf()],
        entries: 0,
    };
    while let Some(path) = inventory.pending.pop() {
        let Some(mut directory) = live_directory(&path).await? else {
            continue;
        };
        while let Some(entry) = directory
            .next_entry()
            .await
            .map_err(|_| Error::internal())?
        {
            let Some(metadata) = live_metadata(&entry.path()).await? else {
                continue;
            };
            inventory.record(entry.path(), metadata)?;
            if inventory.full() {
                return Ok(inventory.total);
            }
        }
    }
    Ok(inventory.total)
}

struct DirectoryInventory {
    total: u64,
    cap: u64,
    pending: Vec<PathBuf>,
    entries: usize,
}
impl DirectoryInventory {
    fn record(&mut self, path: PathBuf, metadata: std::fs::Metadata) -> Result<()> {
        self.entries += 1;
        if self.entries > policy::CACHE_FILE_COUNT {
            return Err(Error::limit("cache file count limit exceeded"));
        }
        if metadata.file_type().is_symlink() {
            return Ok(());
        }
        if metadata.is_dir() {
            self.pending.push(path);
        } else {
            self.total = self.total.saturating_add(metadata.len());
        }
        Ok(())
    }
    fn full(&self) -> bool {
        self.total > self.cap
    }
}

async fn live_directory(path: &Path) -> Result<Option<tokio::fs::ReadDir>> {
    match tokio::fs::read_dir(path).await {
        Ok(dir) => Ok(Some(dir)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(Error::internal()),
    }
}
async fn live_metadata(path: &Path) -> Result<Option<std::fs::Metadata>> {
    match tokio::fs::symlink_metadata(path).await {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(Error::internal()),
    }
}
