// SPDX-License-Identifier: MIT OR Apache-2.0

//! Opening a plan file whose path may change at any time.

use super::Root;
use std::{
    fs::File,
    io::{self, ErrorKind},
    path::Path,
};

/// Opens the regular file at `path`, or returns `None` when there isn't one. The caller checked the
/// path, but it may have changed since. With a `root`, the file is the one in the directory that was
/// opened as the root, whatever is at the root's path by now, and no link met on the way can lead
/// out of it, even one put there while this runs. Without one, a directory that became a link is
/// followed. If the final component is a link, that isn't followed.
pub(super) fn open_regular(path: &Path, root: Option<&Root>) -> io::Result<Option<File>> {
    let opened = match root {
        Some(root) => open_beneath(root, path),
        None => open_by_name(path),
    };
    opened.map_or_else(
        |error| if gone(&error) { Ok(None) } else { Err(error) },
        |file| Ok(Some(file)),
    )
}

/// Opens `path` relative to the handle of `root`, which it is inside of by its text.
fn open_beneath(root: &Root, path: &Path) -> io::Result<File> {
    let inside = path.strip_prefix(&root.path).map_err(io::Error::other)?;
    regular(root.dir.symlink_metadata(inside)?.is_file())?;
    open_inside(&root.dir, inside)
}

/// Opens `inside` in `dir`. The open flags alone don't keep a final link from being followed: where
/// the system can't confine an open to a directory, the path is walked one component at a time,
/// and a link met last is read and walked too unless that is turned off.
fn open_inside(dir: &cap_std::fs::Dir, inside: &Path) -> io::Result<File> {
    use cap_fs_ext::{FollowSymlinks, OpenOptionsFollowExt};
    use cap_std::fs::OpenOptionsExt;
    let mut options = cap_std::fs::OpenOptions::new();
    options
        .read(true)
        .follow(FollowSymlinks::No)
        .custom_flags(OPEN_FLAGS);
    let file = dir.open_with(inside, &options)?.into_std();
    regular(file.metadata()?.is_file())?;
    Ok(file)
}

fn open_by_name(path: &Path) -> io::Result<File> {
    regular(std::fs::symlink_metadata(path)?.is_file())?;
    open_unfollowed(path)
}

fn open_unfollowed(path: &Path) -> io::Result<File> {
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt;
    #[cfg(windows)]
    use std::os::windows::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(OPEN_FLAGS)
        .open(path)?;
    regular(file.metadata()?.is_file())?;
    Ok(file)
}

/// The file may have been swapped since it was checked, so opening it doesn't follow a link or wait
/// for a FIFO.
#[cfg(unix)]
const OPEN_FLAGS: i32 = libc::O_NOFOLLOW | libc::O_NONBLOCK;
#[cfg(windows)]
const OPEN_FLAGS: u32 = crate::policy::OPEN_REPARSE_POINT;

/// Anything but a regular file is the same as none.
fn regular(is_file: bool) -> io::Result<()> {
    is_file.then_some(()).ok_or(ErrorKind::NotFound.into())
}

/// Whether `error` says that a path leads to no file that may be read.
fn gone(error: &io::Error) -> bool {
    match error.kind() {
        ErrorKind::NotFound | ErrorKind::NotADirectory => true,
        // A link that leads out of the root. The system's own refusal has a code.
        ErrorKind::PermissionDenied => error.raw_os_error().is_none(),
        // How `O_NOFOLLOW` refuses a link.
        #[cfg(unix)]
        _ => error.raw_os_error() == Some(libc::ELOOP),
        #[cfg(not(unix))]
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use super::*;
    #[cfg(unix)]
    use std::path::PathBuf;

    /// A directory that holds `dirs`, each with an `a.md` whose text is the directory's name, and
    /// the one named `root` opened as a root.
    #[cfg(unix)]
    fn rooted(dirs: [&str; 2]) -> (tempfile::TempDir, PathBuf, Root) {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        for name in dirs {
            std::fs::create_dir_all(base.join(name)).unwrap();
            std::fs::write(base.join(name).join("a.md"), name).unwrap();
        }
        let root = Root::open(base.join("root")).unwrap();
        (dir, base, root)
    }

    #[cfg(unix)]
    fn text(file: Option<File>) -> String {
        std::io::read_to_string(file.unwrap()).unwrap()
    }

    /// As when a link takes the file's place after its metadata was checked.
    #[cfg(unix)]
    #[test]
    fn a_link_found_at_open_is_a_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let (target, link) = (dir.path().join("target"), dir.path().join("link"));
        std::fs::write(&target, "x").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(gone(&open_unfollowed(&link).unwrap_err()));
        open_unfollowed(&target).unwrap();

        // The same beneath a root, where the link leads to a file that the root holds.
        let root = Root::open(dir.path().to_owned()).unwrap();
        let opened = open_inside(&root.dir, Path::new("link"));
        assert!(gone(&opened.unwrap_err()));
        open_inside(&root.dir, Path::new("target")).unwrap();
    }

    /// As when a directory is swapped for a link after the path was checked.
    #[cfg(unix)]
    #[test]
    fn a_file_is_opened_only_beneath_its_root() {
        use std::os::unix::fs::symlink;
        let (_dir, base, root) = rooted(["root/inside", "outside"]);
        let root_path = root.path.clone();
        symlink("../outside", root_path.join("relative")).unwrap();
        symlink(base.join("outside"), root_path.join("absolute")).unwrap();
        for dir in ["relative", "absolute"] {
            let path = root_path.join(dir).join("a.md");
            assert!(open_regular(&path, None).unwrap().is_some(), "{dir}");
            assert!(open_regular(&path, Some(&root)).unwrap().is_none(), "{dir}");
        }
        let inside = root_path.join("inside/a.md");
        assert!(open_regular(&inside, Some(&root)).unwrap().is_some());
        assert!(open_regular(&root_path, Some(&root)).unwrap().is_none());
    }

    /// As when the root, or a directory above it, is renamed and a link put at its path between
    /// the check of a file's path and its open.
    #[cfg(unix)]
    #[test]
    fn a_file_is_opened_in_the_root_that_was_opened_not_what_took_its_place() {
        let (_dir, base, root) = rooted(["root", "outside"]);
        std::fs::rename(base.join("root"), base.join("moved")).unwrap();
        std::os::unix::fs::symlink(base.join("outside"), base.join("root")).unwrap();

        let path = base.join("root/a.md");
        assert_eq!(text(open_regular(&path, None).unwrap()), "outside");
        assert_eq!(text(open_regular(&path, Some(&root)).unwrap()), "root");
        std::fs::remove_file(base.join("moved/a.md")).unwrap();
        assert!(open_regular(&path, Some(&root)).unwrap().is_none());
    }
}
