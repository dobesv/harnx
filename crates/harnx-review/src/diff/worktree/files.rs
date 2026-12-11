// SPDX-License-Identifier: MIT OR Apache-2.0

use super::Worktree;
use crate::{
    config::Limits,
    diff::{entry, tree, Tree},
    error::{Error, Result},
    git::Git,
    model::FileEntry,
    policy,
};
use std::{collections::BTreeMap, path::Path};

pub async fn worktree_files(
    git: &Git,
    root: &Path,
    base: &str,
    current: &Worktree,
    limits: &Limits,
) -> Result<Vec<FileEntry>> {
    let old = tree(git, root, base, limits).await?;
    let mut files = changed_worktree_files(&old, &current.tree, limits)?;
    coalesce_exact_renames(&mut files)?;
    populate_worktree_stats(git, root, &mut files, limits).await?;
    Ok(files)
}

fn changed_worktree_files(old: &Tree, current: &Tree, limits: &Limits) -> Result<Vec<FileEntry>> {
    let mut new = current.clone();
    let same: BTreeMap<_, _> = old
        .iter()
        .filter_map(|(path, blob)| {
            new.get(path)
                .filter(|current| {
                    (current.id == blob.id
                        || current.id.strip_prefix("worktree:") == Some(blob.id.as_str()))
                        && current.mode == blob.mode
                })
                .map(|_| (path.clone(), ()))
        })
        .collect();
    let mut files = Vec::new();
    for (path, blob) in old {
        if same.contains_key(path) {
            new.remove(path);
            continue;
        }
        let new_blob = new.remove(path);
        files.push(entry(
            if new_blob.is_some() { "M" } else { "D" },
            Some((path, blob)),
            new_blob.as_ref().map(|b| (path.as_str(), b)),
            limits,
        ));
    }
    for (path, blob) in new {
        files.push(entry("A", None, Some((&path, &blob)), limits));
    }
    if files.len() > limits.max_files {
        return Err(Error::limit("comparison file count exceeded"));
    }
    Ok(files)
}

fn coalesce_exact_renames(files: &mut Vec<FileEntry>) -> Result<()> {
    // Exact renames, including untracked destinations, without touching the checkout index.
    let mut remove = Vec::new();
    for i in 0..files.len() {
        if files[i].status != "D" || files[i].large {
            continue;
        }
        let hash = format!(
            "worktree:{}",
            files[i].old_id.as_deref().ok_or_else(Error::internal)?
        );
        if let Some(j) = (0..files.len())
            .find(|j| files[*j].status == "A" && files[*j].new_id.as_deref() == Some(&hash))
        {
            files[i].status = "R100".into();
            files[i].new_path = files[j].new_path.clone();
            files[i].new_id = files[j].new_id.clone();
            files[i].new_mode = files[j].new_mode.clone();
            files[j].status = "paired".into();
            remove.push(j);
        }
    }
    remove.sort_unstable();
    for i in remove.into_iter().rev() {
        files.remove(i);
    }
    files.sort_by(|a, b| a.path().cmp(b.path()));
    Ok(())
}

async fn populate_worktree_stats(
    git: &Git,
    root: &Path,
    files: &mut [FileEntry],
    limits: &Limits,
) -> Result<()> {
    // Derive line stats for bounded text; oversized files remain file-commentable placeholders.
    for file in files {
        if file.large || file.binary {
            continue;
        }
        let content = crate::diff::content::contents(git, root, file, true, limits).await?;
        if content.placeholder.is_some() {
            file.binary |= content.placeholder.as_deref() == Some("binary");
            continue;
        }
        let diff = similar::TextDiff::configure()
            .timeout(std::time::Duration::from_millis(policy::TEXT_DIFF_MILLIS))
            .diff_lines(
                content.old_content.as_deref().unwrap_or(""),
                content.new_content.as_deref().unwrap_or(""),
            );
        file.additions = Some(
            diff.iter_all_changes()
                .filter(|c| c.tag() == similar::ChangeTag::Insert)
                .count() as u64,
        );
        file.deletions = Some(
            diff.iter_all_changes()
                .filter(|c| c.tag() == similar::ChangeTag::Delete)
                .count() as u64,
        );
    }
    Ok(())
}
