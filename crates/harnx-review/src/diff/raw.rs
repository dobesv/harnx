// SPDX-License-Identifier: MIT OR Apache-2.0

//! Committed comparisons only need metadata for changed paths. A full tree
//! listing would charge every unchanged path against the worktree scan limit.

use super::{entry, Blob};
use crate::{
    config::Limits,
    error::{Error, Result},
    git::Git,
    model::{is_oid, validate_path, FileEntry},
};
use std::path::Path;

struct Change<'a> {
    status: &'a str,
    old: Option<(&'a str, Blob)>,
    new: Option<(&'a str, Blob)>,
}

pub(super) async fn files(
    git: &Git,
    path: &Path,
    raw: &str,
    limits: &Limits,
) -> Result<Vec<FileEntry>> {
    let mut records = raw.split_terminator('\0');
    let mut changes = Vec::new();
    while let Some(meta) = records.next() {
        if changes.len() >= limits.max_files {
            return Err(Error::limit("comparison file count exceeded"));
        }
        changes.push(parse_change(meta, &mut records)?);
    }
    populate_sizes(git, path, &mut changes).await?;
    Ok(changes
        .iter()
        .map(|change| {
            entry(
                change.status,
                change.old.as_ref().map(|(name, blob)| (*name, blob)),
                change.new.as_ref().map(|(name, blob)| (*name, blob)),
                limits,
            )
        })
        .collect())
}

fn parse_change<'a>(
    meta: &'a str,
    records: &mut impl Iterator<Item = &'a str>,
) -> Result<Change<'a>> {
    // --raw -z --no-abbrev: :oldmode newmode oldoid newoid status NUL path NUL [path NUL]
    let fields = meta.strip_prefix(':').ok_or_else(Error::internal)?;
    let mut fields = fields.split_whitespace();
    let old_mode = fields.next().ok_or_else(Error::internal)?;
    let new_mode = fields.next().ok_or_else(Error::internal)?;
    let old_id = fields.next().ok_or_else(Error::internal)?;
    let new_id = fields.next().ok_or_else(Error::internal)?;
    let status = fields.next().ok_or_else(Error::internal)?;
    let old_path = records.next().ok_or_else(Error::internal)?;
    validate_path(old_path)?;
    let new_path = if status.starts_with(['R', 'C']) {
        let path = records.next().ok_or_else(Error::internal)?;
        validate_path(path)?;
        path
    } else {
        old_path
    };
    Ok(Change {
        status,
        old: side(old_path, old_mode, old_id)?,
        new: side(new_path, new_mode, new_id)?,
    })
}

fn side<'a>(path: &'a str, mode: &str, id: &str) -> Result<Option<(&'a str, Blob)>> {
    if mode == "000000" {
        return Ok(None);
    }
    if !is_oid(id) {
        return Err(Error::internal());
    }
    Ok(Some((
        path,
        Blob {
            id: id.into(),
            mode: mode.into(),
            size: 0,
            binary: mode == "160000",
        },
    )))
}

async fn populate_sizes(git: &Git, path: &Path, changes: &mut [Change<'_>]) -> Result<()> {
    // Gitlinks refer to commits in other repositories. Only query actual blobs.
    let blobs: Vec<_> = changes
        .iter_mut()
        .flat_map(|change| change.old.iter_mut().chain(&mut change.new))
        .map(|(_, blob)| blob)
        .filter(|blob| !blob.binary)
        .collect();
    if blobs.is_empty() {
        return Ok(());
    }
    let mut input = String::new();
    for blob in &blobs {
        input.push_str(&blob.id);
        input.push('\n');
    }
    let output = git
        .run_with_input(
            Some(path),
            &["cat-file", "--batch-check=%(objectsize)"],
            None,
            None,
            Some(input.as_bytes()),
        )
        .await?
        .checked()?;
    let mut sizes = output.text()?.lines();
    for blob in blobs {
        blob.size = sizes
            .next()
            .ok_or_else(Error::internal)?
            .parse()
            .map_err(|_| Error::unavailable())?;
    }
    Ok(())
}
