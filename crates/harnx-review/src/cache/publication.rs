// SPDX-License-Identifier: MIT OR Apache-2.0

//! Bound warm publication's file growth before exposing any new proof/tracking ref.
//! Git's files backend writes 40-hex OIDs plus newline. Packed-ref pruning only shrinks
//! existing data; loose replacements are charged without credit for the pruned refs.

use super::{layout::BINDING, Binding, Cache};
use crate::error::{Error, Result};
use std::path::Path;

pub(super) const TRACKING: &str = "refs/remotes/origin/";
pub(super) const PUBLISHED: &str = "refs/harnx-review/published/";
const LOOSE_REF_BYTES: u64 = 41;
// update_refs disables creation of reflogs and fixes the committer identity. Existing
// logs still append: two SHA-1s, identity, a u64 timestamp, timezone and line separator.
const REFLOG_APPEND_BYTES: u64 =
    "0000000000000000000000000000000000000000 0000000000000000000000000000000000000000 harnx-review <cache@localhost> 18446744073709551615 +0000\t\n".len() as u64;

impl Cache {
    pub(super) async fn publication_size(
        &self,
        path: &Path,
        references: &[String],
        binding: Option<&Binding>,
    ) -> Result<u64> {
        let mut bytes =
            crate::git::directory_bytes(path, self.config.limits.max_repo_bytes).await?;
        for reference in references {
            bytes = bytes.saturating_add(
                LOOSE_REF_BYTES
                    .saturating_sub(file_bytes(&path.join(reference)).await?.unwrap_or(0)),
            );
            if file_bytes(&path.join("logs").join(reference))
                .await?
                .is_some()
            {
                bytes = bytes.saturating_add(REFLOG_APPEND_BYTES);
            }
        }
        if let Some(binding) = binding {
            let written = serde_json::to_vec(binding)
                .map_err(|_| Error::internal())?
                .len() as u64;
            bytes = bytes.saturating_add(
                written.saturating_sub(file_bytes(&path.join(BINDING)).await?.unwrap_or(0)),
            );
        }
        Ok(bytes)
    }
}

async fn file_bytes(path: &Path) -> Result<Option<u64>> {
    match tokio::fs::symlink_metadata(path).await {
        Ok(metadata) if metadata.is_file() => Ok(Some(metadata.len())),
        // A pruned branch can change from topic to topic/new or the reverse. Neither
        // its current directory nor its current parent file is a replacement credit.
        Ok(metadata) if metadata.is_dir() => Ok(None),
        Ok(_) => Err(Error::forbidden()),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(_) => Err(Error::internal()),
    }
}
