// SPDX-License-Identifier: MIT OR Apache-2.0

use super::local::{blob_id, read_local};
use crate::model::{FileContent, Quote, Side};
use crate::policy;
use crate::{
    config::Limits,
    error::{Error, Result},
    git::Git,
    model::FileEntry,
};
use std::path::Path;

pub async fn blob_bytes(git: &Git, root: &Path, oid: &str, cap: usize) -> Result<Vec<u8>> {
    if !crate::model::is_oid(oid) {
        return Err(Error::invalid("invalid blob id"));
    }
    let size = git
        .run(Some(root), &["cat-file", "-s", oid], None, None)
        .await?
        .checked()?;
    let size: usize = size
        .text()?
        .trim()
        .parse()
        .map_err(|_| Error::unavailable())?;
    if size > cap {
        return Err(Error::limit("file exceeds rendered byte limit"));
    }
    let result = git
        .run(Some(root), &["cat-file", "blob", oid], None, None)
        .await?
        .checked()
        .map_err(|_| Error::unavailable())?;
    if result.stdout.len() != size || blob_id(&result.stdout) != oid {
        return Err(Error::unavailable());
    }
    Ok(result.stdout)
}

pub async fn file_content(
    git: &Git,
    root: &Path,
    file: &FileEntry,
    local: bool,
    limits: &Limits,
) -> Result<FileContent> {
    let mut content = contents(git, root, file, local, limits).await?;
    if content.placeholder.is_some() {
        return Ok(content);
    }
    let diff = similar::TextDiff::configure()
        .timeout(std::time::Duration::from_millis(policy::TEXT_DIFF_MILLIS))
        .diff_lines(
            content.old_content.as_deref().unwrap_or(""),
            content.new_content.as_deref().unwrap_or(""),
        );
    let patch = diff
        .unified_diff()
        .context_radius(policy::PATCH_CONTEXT_LINES)
        .header(
            file.old_path.as_deref().unwrap_or("/dev/null"),
            file.new_path.as_deref().unwrap_or("/dev/null"),
        )
        .to_string();
    if patch.len() > limits.max_file_bytes * policy::PATCH_SIZE_MULTIPLIER {
        content.placeholder = Some("large_patch".into());
    } else {
        content.patch = Some(patch);
    }
    Ok(content)
}

pub(super) async fn contents(
    git: &Git,
    root: &Path,
    file: &FileEntry,
    local: bool,
    limits: &Limits,
) -> Result<FileContent> {
    let mut content = FileContent {
        file: file.clone(),
        old_content: None,
        new_content: None,
        patch: None,
        placeholder: placeholder_reason(file).map(str::to_owned),
    };
    if content.placeholder.is_some() {
        return Ok(content);
    }
    let (old, new) = tokio::try_join!(
        side_text(
            git,
            root,
            (&file.old_id, &file.old_path),
            local,
            limits.max_file_bytes
        ),
        side_text(
            git,
            root,
            (&file.new_id, &file.new_path),
            local,
            limits.max_file_bytes
        )
    )?;
    if (file.old_id.is_some() && old.is_none()) || (file.new_id.is_some() && new.is_none()) {
        return Ok(binary_placeholder(content));
    }
    content.old_content = old;
    content.new_content = new;
    Ok(content)
}

fn placeholder_reason(file: &FileEntry) -> Option<&'static str> {
    if file.large {
        return Some("large");
    }
    if file.binary {
        return Some("binary");
    }
    if file
        .old_mode
        .as_deref()
        .is_some_and(|m| m != "100644" && m != "100755")
        || file
            .new_mode
            .as_deref()
            .is_some_and(|m| m != "100644" && m != "100755")
    {
        return Some("symlink_or_submodule");
    }
    None
}

async fn side_text(
    git: &Git,
    root: &Path,
    side: (&Option<String>, &Option<String>),
    local: bool,
    cap: usize,
) -> Result<Option<String>> {
    let (id, path) = side;
    let Some(id) = id else {
        return Ok(None);
    };
    let bytes = if local && id.starts_with("worktree:") {
        let bytes = read_local(root, path.as_deref().ok_or_else(Error::internal)?, cap).await?;
        if format!("worktree:{}", blob_id(&bytes)) != *id {
            return Err(Error::stale());
        }
        bytes
    } else {
        blob_bytes(git, root, id, cap).await?
    };
    if bytes.contains(&0) {
        return Ok(None);
    }
    Ok(String::from_utf8(bytes).ok())
}

pub fn quote(content: &FileContent, side: Side, start: u32, end: u32) -> Result<Quote> {
    if content.placeholder.is_some() {
        return Err(Error::invalid(
            "line annotations unavailable for placeholder files; use file-level comment",
        ));
    }
    let (text, id) = match side {
        Side::Old => (&content.old_content, &content.file.old_id),
        Side::New => (&content.new_content, &content.file.new_id),
    };
    let (Some(text), Some(id)) = (text, id) else {
        return Err(Error::invalid("selected side has no content"));
    };
    Ok(Quote {
        side,
        start,
        end,
        text: quoted_lines(text, start, end)?,
        blob_id: id.clone(),
    })
}

/// Lines `start..=end` (1-based, inclusive) of `text`, within the quote span and size limits.
pub(crate) fn quoted_lines(text: &str, start: u32, end: u32) -> Result<String> {
    let lines: Vec<_> = text.split_inclusive('\n').collect();
    if start == 0
        || end < start
        || end as usize > lines.len()
        || end - start > policy::QUOTE_LINE_SPAN
    {
        return Err(Error::invalid("invalid line range (maximum 201 lines)"));
    }
    let text = lines[start as usize - 1..end as usize].concat();
    if text.len() > policy::QUOTE_BYTES {
        return Err(Error::limit("quoted context exceeds 16 KiB"));
    }
    Ok(text)
}

fn binary_placeholder(mut content: FileContent) -> FileContent {
    content.placeholder = Some("binary".into());
    content.old_content = None;
    content.new_content = None;
    content
}
