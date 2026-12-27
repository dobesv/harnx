// SPDX-License-Identifier: MIT OR Apache-2.0

//! The files of a file plan as they are on disk now, and the plan items they make up.

mod open;

use super::{
    super::{ItemContent, PlanItemKind, PlanSourceError},
    roots::Root,
};
use anyhow::anyhow;
use sha2::{Digest as _, Sha256};
use std::{
    fs::File,
    io::{self, ErrorKind, Read as _},
    path::{Path, PathBuf},
};

/// The browser sends revisions back as JSON numbers, which are exact only up to 2^53.
const REVISION_MASK: u64 = (1 << 53) - 1;
const READ_FAILED: &str = "reading a plan file failed";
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

/// How a file is read.
pub(super) struct Access {
    /// The directory that nothing may lead out of, which holds the file's path. `None` opens the
    /// path wherever it leads.
    pub root: Option<Root>,
    pub denied: Denied,
}

/// What a file is when permissions keep its path from being resolved.
pub(super) enum Denied {
    /// The same as a missing one.
    Missing,
    /// One that can't be read, though it may well exist.
    Unreadable,
}

impl PlanFile {
    /// Reads the file as it is now. At most one byte over `max` is read, however large it is. A
    /// file whose path leads somewhere else now, or can't be resolved, is a missing one: someone
    /// who can write in an allowed directory could otherwise swap a directory for a link that leads
    /// out, or for one that keeps the rest of the plan from loading.
    pub(super) fn read(self, max: usize, access: Access) -> Result<ItemContent, PlanSourceError> {
        if let Some(reason) = moved(&self.path, access.denied)? {
            eprintln!(
                "harnx-review plan file {}: {reason}, so it is not read",
                self.url
            );
            return Err(PlanSourceError::NotFound(self.url));
        }
        let opened = open::open_regular(&self.path, access.root.as_ref());
        let Some(file) = opened.map_err(read_failed)? else {
            return Err(PlanSourceError::NotFound(self.url));
        };
        let bytes = read_bounded(file, max as u64)?;
        let revision = revision_of(&bytes);
        let content = String::from_utf8(bytes)
            .map_err(|_| PlanSourceError::Read(anyhow!("not UTF-8 text").context(READ_FAILED)))?;
        Ok(ItemContent {
            title: title(&content, &self.path),
            url: self.url,
            kind: self.kind,
            content,
            revision,
        })
    }
}

/// Why the canonical `path` no longer leads to what it did, if it doesn't.
fn moved(path: &Path, denied: Denied) -> Result<Option<String>, PlanSourceError> {
    match (path.canonicalize(), denied) {
        (Ok(now), _) if now == path => Ok(None),
        (Ok(_), _) => Ok(Some("its path now resolves elsewhere".to_owned())),
        (Err(error), Denied::Unreadable) if error.kind() == ErrorKind::PermissionDenied => {
            Err(read_failed(error))
        }
        (Err(error), _) => Ok(Some(format!("its path can't be resolved ({error})"))),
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
    PlanSourceError::Read(anyhow!(error).context(READ_FAILED))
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
        // The temporary directory may itself be under a link.
        let path = dir.path().canonicalize().unwrap().join("plan.md");
        std::fs::write(&path, "# Real\n").unwrap();
        let file = PlanFile {
            url: "cid:plan".into(),
            kind: PlanItemKind::Index,
            path,
        };
        let access = Access {
            root: None,
            denied: Denied::Missing,
        };
        assert_eq!(file.read(usize::MAX, access).unwrap().content, "# Real\n");
    }

    /// The same path would otherwise be registered for one file and serve another.
    #[cfg(unix)]
    #[test]
    fn a_path_through_a_link_inside_the_root_is_a_missing_file() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        std::fs::create_dir(root.join("notes")).unwrap();
        std::fs::write(root.join("notes/a.md"), "x").unwrap();
        std::os::unix::fs::symlink("notes", root.join("link")).unwrap();
        let read = |name: &str| {
            let file = PlanFile {
                url: name.into(),
                kind: PlanItemKind::Note,
                path: root.join(name),
            };
            let access = Access {
                root: Some(Root::open(root.clone()).unwrap()),
                denied: Denied::Missing,
            };
            file.read(64, access)
        };
        assert_eq!(read("notes/a.md").unwrap().content, "x");
        let through_link = read("link/a.md");
        assert!(matches!(through_link, Err(PlanSourceError::NotFound(_))));
    }

    #[test]
    fn revisions_survive_a_json_number_and_are_never_zero() {
        // SHA-256("abc") starts ba7816bf 8f01cfea.
        assert_eq!(revision_of(b"abc"), 0xba7816bf8f01cfea & ((1 << 53) - 1));
        assert_eq!(revision_from([0; 8]), 1);
        assert_eq!(revision_from([0xff; 8]), (1 << 53) - 1);
    }
}
