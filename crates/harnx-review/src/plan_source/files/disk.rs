// SPDX-License-Identifier: MIT OR Apache-2.0

//! The files of a file plan as they are on disk now, and the plan items they make up.

use super::super::{ItemContent, PlanItemKind, PlanSourceError};
use anyhow::anyhow;
use sha2::{Digest as _, Sha256};
use std::{
    fs::File,
    io::{self, ErrorKind, Read as _},
    path::{Path, PathBuf},
};

/// The browser sends revisions back as JSON numbers, which are exact only up to 2^53.
const REVISION_MASK: u64 = (1 << 53) - 1;
/// The shortest Markdown code fence.
const FENCE_LENGTH: usize = 3;
/// A Markdown line indented by this many spaces is code, so it can't be a fence.
const CODE_INDENT: usize = 4;

/// One item of a file plan.
pub(super) struct PlanFile {
    pub url: String,
    pub kind: PlanItemKind,
    pub path: PathBuf,
}

impl PlanFile {
    /// Reads the file as it is now. At most one byte over `max` is read, however large it is.
    pub(super) fn read(self, max: usize) -> Result<ItemContent, PlanSourceError> {
        let Some(file) = open_regular(&self.path).map_err(read_failed)? else {
            return Err(PlanSourceError::NotFound(self.url));
        };
        let bytes = read_bounded(file, max as u64)?;
        let revision = revision_of(&bytes);
        let content = String::from_utf8(bytes)
            .map_err(|_| PlanSourceError::Read(anyhow!("plan file is not UTF-8")))?;
        Ok(ItemContent {
            title: title(&content, &self.path),
            url: self.url,
            kind: self.kind,
            content,
            revision,
        })
    }
}

/// The file's content, unless it is over `max` bytes long.
fn read_bounded(file: File, max: u64) -> Result<Vec<u8>, PlanSourceError> {
    let within = |size: u64| {
        (size <= max)
            .then_some(())
            .ok_or(PlanSourceError::TooLarge { size, max })
    };
    within(file.metadata().map_err(read_failed)?.len())?;
    let mut bytes = Vec::new();
    file.take(max.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(read_failed)?;
    // The file may have grown since its size was read.
    within(bytes.len() as u64)?;
    Ok(bytes)
}

fn read_failed(error: io::Error) -> PlanSourceError {
    PlanSourceError::Read(anyhow!(error).context("reading a plan file failed"))
}

/// `path` resolved to the regular file it names, which must be readable. Errors name it as `given`.
pub(super) async fn canonical_file(path: &Path, given: &Path) -> Result<String, PlanSourceError> {
    let not_found = || PlanSourceError::NotFound(given.display().to_string());
    let canonical = tokio::fs::canonicalize(path)
        .await
        .map_err(|_| not_found())?;
    let opened = {
        let canonical = canonical.clone();
        blocking(move || Ok(open_regular(&canonical))).await?
    };
    if !matches!(opened, Ok(Some(_))) {
        return Err(not_found());
    }
    canonical
        .into_os_string()
        .into_string()
        .map_err(|_| PlanSourceError::InvalidPaths("plan file paths must be valid UTF-8"))
}

/// Opens the regular file at `path`, or returns `None` when there isn't one. The path had no links
/// in it when it was registered. If its final component has become a link since, that isn't
/// followed. Parent directories are trusted: only someone the user
/// lets write there can replace them.
fn open_regular(path: &Path) -> io::Result<Option<File>> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => (),
        Ok(_) => return Ok(None),
        Err(error) if missing(&error) => return Ok(None),
        Err(error) => return Err(error),
    }
    open_unfollowed(path)
}

/// The file may have been swapped since it was checked, so this doesn't follow a link or wait for
/// a FIFO.
fn open_unfollowed(path: &Path) -> io::Result<Option<File>> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(crate::policy::OPEN_REPARSE_POINT);
    }
    match options.open(path) {
        Ok(file) => Ok(file.metadata()?.is_file().then_some(file)),
        Err(error) if missing(&error) => Ok(None),
        // How `O_NOFOLLOW` refuses a link.
        #[cfg(unix)]
        Err(error) if error.raw_os_error() == Some(libc::ELOOP) => Ok(None),
        Err(error) => Err(error),
    }
}

fn missing(error: &io::Error) -> bool {
    matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
}

/// Runs file work off the async threads.
pub(super) async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, PlanSourceError> + Send + 'static,
) -> Result<T, PlanSourceError> {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|error| Err(PlanSourceError::Read(error.into())))
}

/// The text of the first `# ` heading outside a fenced code block that isn't blank, else the file
/// name.
fn title(content: &str, path: &Path) -> String {
    let mut fence = None;
    content
        .lines()
        .filter(|line| !in_fence(&mut fence, line))
        .find_map(|line| {
            let heading = line.strip_prefix("# ")?.trim();
            (!heading.is_empty()).then_some(heading)
        })
        .map_or_else(
            || {
                let name = path.file_name().unwrap_or_default();
                name.to_string_lossy().into_owned()
            },
            str::to_owned,
        )
}

/// Whether `line` belongs to a fenced code block, its fences included. `open` is the character and
/// length of the fence the block began with, while inside one.
fn in_fence(open: &mut Option<(char, usize)>, line: &str) -> bool {
    let text = line.trim_start_matches(' ');
    let marker = text.chars().next().filter(|c| matches!(c, '`' | '~'));
    let fence = marker
        .filter(|_| line.len() - text.len() < CODE_INDENT)
        .map(|c| {
            let rest = text.trim_start_matches(c);
            (c, text.len() - rest.len(), rest)
        });
    match (*open, fence) {
        (Some((c, length)), Some((marker, count, rest)))
            if marker == c && count >= length && rest.trim().is_empty() =>
        {
            *open = None;
            true
        }
        (Some(_), _) => true,
        // Backticks later in the line make it inline code.
        (None, Some((c, count, rest)))
            if count >= FENCE_LENGTH && !(c == '`' && rest.contains('`')) =>
        {
            *open = Some((c, count));
            true
        }
        (None, _) => false,
    }
}

/// A revision that changes with the content, since a file has no revision of its own.
fn revision_of(content: &[u8]) -> u64 {
    let mut start = [0; size_of::<u64>()];
    start.copy_from_slice(&Sha256::digest(content)[..size_of::<u64>()]);
    revision_from(start)
}

/// Never 0, which would mean the item doesn't exist.
fn revision_from(hash_start: [u8; size_of::<u64>()]) -> u64 {
    (u64::from_be_bytes(hash_start) & REVISION_MASK).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_skip_fenced_code_and_blank_headings() {
        let path = Path::new("plan.md");
        for content in [
            "```sh\n# install\n```\n# Real\n",
            "~~~\n# install\n```\n# still code\n~~~\n# Real\n",
            "````\n```\n# install\n````\n# Real\n",
            "  ```\n# install\n  ```  \n# Real\n",
            "```sh\n# install\n``` not a close\n# still code\n```\n# Real\n",
            "```inline``` code\n# Real\n",
            "    ```\n# Real\n",
            "#  \n# Real\n",
        ] {
            assert_eq!(title(content, path), "Real", "{content}");
        }
        assert_eq!(title("```\n# never closed\n", path), "plan.md");
    }

    #[test]
    fn a_file_can_be_read_without_a_size_limit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plan.md");
        std::fs::write(&path, "# Real\n").unwrap();
        let file = PlanFile {
            url: "cid:plan".into(),
            kind: PlanItemKind::Index,
            path,
        };
        assert_eq!(file.read(usize::MAX).unwrap().content, "# Real\n");
    }

    /// As when a link takes the file's place after its metadata was checked.
    #[cfg(unix)]
    #[test]
    fn a_link_found_at_open_is_a_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let (target, link) = (dir.path().join("target"), dir.path().join("link"));
        std::fs::write(&target, "x").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(open_unfollowed(&link).unwrap().is_none());
        assert!(open_unfollowed(&target).unwrap().is_some());
    }

    #[test]
    fn revisions_survive_a_json_number_and_are_never_zero() {
        // SHA-256("abc") starts ba7816bf 8f01cfea.
        assert_eq!(revision_of(b"abc"), 0xba7816bf8f01cfea & ((1 << 53) - 1));
        assert_eq!(revision_from([0; 8]), 1);
        assert_eq!(revision_from([0xff; 8]), (1 << 53) - 1);
    }
}
