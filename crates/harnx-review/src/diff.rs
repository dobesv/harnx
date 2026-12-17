// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::policy;
use std::{collections::BTreeMap, path::Path};

use crate::{
    config::Limits,
    error::{Error, Result},
    git::Git,
    model::{validate_path, FileEntry},
};

#[derive(Clone, Debug)]
pub struct Blob {
    pub id: String,
    pub mode: String,
    pub size: u64,
    pub binary: bool,
}
pub type Tree = BTreeMap<String, Blob>;

pub async fn tree(git: &Git, path: &Path, commit: &str, limits: &Limits) -> Result<Tree> {
    let result = git
        .run(
            Some(path),
            &["ls-tree", "-r", "-l", "-z", "--full-tree", commit],
            None,
            None,
        )
        .await?
        .checked()?;
    let mut tree = Tree::new();
    for record in result.stdout.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        let record = std::str::from_utf8(record)
            .map_err(|_| Error::invalid("repository contains non-UTF-8 paths"))?;
        let (meta, name) = record.split_once('\t').ok_or_else(Error::internal)?;
        validate_path(name)?;
        let fields: Vec<_> = meta.split_whitespace().collect();
        if fields.len() != policy::TREE_METADATA_FIELDS {
            return Err(Error::internal());
        }
        tree.insert(
            name.into(),
            Blob {
                id: fields[2].into(),
                mode: fields[0].into(),
                size: fields[3].parse().unwrap_or(0),
                binary: fields[1] != "blob",
            },
        );
        if tree.len() > limits.max_tree_files {
            return Err(Error::limit("repository tree file count exceeded"));
        }
    }
    Ok(tree)
}

pub async fn committed_files(
    git: &Git,
    path: &Path,
    base: &str,
    head: &str,
    limits: &Limits,
) -> Result<Vec<FileEntry>> {
    let old = tree(git, path, base, limits).await?;
    let new = tree(git, path, head, limits).await?;
    let raw = git
        .run(
            Some(path),
            &[
                "diff",
                "--raw",
                "-z",
                "-M",
                "--no-abbrev",
                "--no-ext-diff",
                "--no-textconv",
                base,
                head,
                "--",
            ],
            None,
            None,
        )
        .await?
        .checked()?;
    let mut files = parse_raw_files(&raw.stdout, &old, &new, limits)?;
    // --numstat -z emits an extra empty-path record followed by both names for renames.
    let stats = git
        .run(
            Some(path),
            &[
                "diff",
                "--numstat",
                "-z",
                "-M",
                "--no-ext-diff",
                "--no-textconv",
                base,
                head,
                "--",
            ],
            None,
            None,
        )
        .await?
        .checked()?;
    apply_numstat(&stats.stdout, &mut files)?;
    Ok(files)
}

fn parse_raw_files(raw: &[u8], old: &Tree, new: &Tree, limits: &Limits) -> Result<Vec<FileEntry>> {
    let records: Vec<_> = raw.split(|b| *b == 0).filter(|r| !r.is_empty()).collect();
    let mut files = Vec::new();
    let mut i = 0;
    while i < records.len() {
        let meta = std::str::from_utf8(records[i]).map_err(|_| Error::internal())?;
        let status = meta.split_whitespace().last().ok_or_else(Error::internal)?;
        let old_path = std::str::from_utf8(records.get(i + 1).ok_or_else(Error::internal)?)
            .map_err(|_| Error::invalid("non-UTF-8 path"))?;
        let renamed = status.starts_with(['R', 'C']);
        let new_path = if renamed {
            std::str::from_utf8(records.get(i + 2).ok_or_else(Error::internal)?)
                .map_err(|_| Error::invalid("non-UTF-8 path"))?
        } else {
            old_path
        };
        validate_path(old_path)?;
        validate_path(new_path)?;
        files.push(entry(
            status,
            old.get(old_path).map(|b| (old_path, b)),
            new.get(new_path).map(|b| (new_path, b)),
            limits,
        ));
        i += if renamed {
            policy::RAW_RENAME_FIELDS
        } else {
            2
        };
        if files.len() > limits.max_files {
            return Err(Error::limit("comparison file count exceeded"));
        }
    }
    Ok(files)
}

fn apply_numstat(stats: &[u8], files: &mut [FileEntry]) -> Result<()> {
    let mut records = stats.split(|b| *b == 0).filter(|r| !r.is_empty());
    for file in files {
        let record = std::str::from_utf8(records.next().ok_or_else(Error::internal)?)
            .map_err(|_| Error::internal())?;
        let mut parts = record.splitn(policy::NUMSTAT_FIELDS, '\t');
        let additions = parts.next().ok_or_else(Error::internal)?;
        let deletions = parts.next().ok_or_else(Error::internal)?;
        let path_part = parts.next().ok_or_else(Error::internal)?;
        if path_part.is_empty() {
            records.next().ok_or_else(Error::internal)?;
            records.next().ok_or_else(Error::internal)?;
        }
        file.binary |= additions == "-" || deletions == "-";
        file.additions = additions.parse().ok();
        file.deletions = deletions.parse().ok();
    }
    Ok(())
}

fn entry(
    status: &str,
    old: Option<(&str, &Blob)>,
    new: Option<(&str, &Blob)>,
    limits: &Limits,
) -> FileEntry {
    FileEntry {
        status: status.into(),
        old_path: old.map(|(p, _)| p.into()),
        new_path: new.map(|(p, _)| p.into()),
        old_id: old.map(|(_, b)| b.id.clone()),
        new_id: new.map(|(_, b)| b.id.clone()),
        old_mode: old.map(|(_, b)| b.mode.clone()),
        new_mode: new.map(|(_, b)| b.mode.clone()),
        additions: None,
        deletions: None,
        binary: old.into_iter().chain(new).any(|(_, b)| b.binary),
        large: old
            .into_iter()
            .chain(new)
            .any(|(_, b)| b.size > limits.max_file_bytes as u64),
    }
}

mod content;
pub(crate) use content::quoted_lines;
mod local;
mod worktree;
pub use content::{blob_bytes, file_content, quote};
pub use worktree::{worktree, worktree_files, Worktree};
