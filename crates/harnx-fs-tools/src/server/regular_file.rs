//! Read one regular file whole.
//!
//! Anything but a regular file is refused before it is opened. On Unix a FIFO
//! swapped in after that check can't make the open wait for a writer. A device
//! swapped in there is still opened, which can wait or have side effects,
//! before the check on the open file refuses it.
//!
//! The allowlist check resolves a path before the file is opened, and
//! anything able to write in an allowed directory can replace a component in
//! between. What that can do depends on the platform:
//!
//! - On Unix a link in any component is refused, so the replacement fails
//!   instead of reaching a file outside the allowlist.
//! - On Windows only a link swapped in as the last component is refused. A
//!   directory replaced by a junction or link is followed, so whoever can make
//!   that swap can have a file outside the allowlist read. `read` and `grep`
//!   have the same race there.

use super::{format_size, internal_error, invalid_params, validate_path, ErrorData, FsServer};
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

#[cfg(unix)]
use {
    rustix::fs::{openat, statat, AtFlags, FileType, Mode, OFlags},
    std::{ffi::OsStr, os::fd::OwnedFd, path::Component},
};

impl FsServer {
    /// Read all of `requested`, which must be a readable regular file of at
    /// most `max_bytes`. Links are resolved first, and the allowlist applies
    /// to what they point at.
    pub(crate) async fn read_regular_file(
        &self,
        requested: &str,
        max_bytes: usize,
    ) -> Result<Vec<u8>, ErrorData> {
        let resolved = validate_path(requested, &self.allowlist).map_err(invalid_params)?;
        tokio::task::spawn_blocking(move || read_resolved(&resolved, max_bytes))
            .await
            .map_err(|error| internal_error(format!("file read task failed: {error}")))?
            .map_err(|error| invalid_params(format!("Cannot read {requested}: {error}")))
    }
}

/// Read `path`, which must already be resolved. The module docs say which
/// links are an error.
fn read_resolved(path: &Path, max_bytes: usize) -> io::Result<Vec<u8>> {
    let file = open_resolved(path)?;
    // Checked on the open file, so replacing the path no longer matters.
    let metadata = file.metadata()?;
    require_regular(metadata.is_file(), metadata.is_dir())?;
    if metadata.len() > max_bytes as u64 {
        return Err(too_large(max_bytes));
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    // The file can grow while it is read.
    file.take(max_bytes as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > max_bytes {
        return Err(too_large(max_bytes));
    }
    Ok(bytes)
}

fn too_large(max_bytes: usize) -> io::Error {
    io::Error::other(format!(
        "file is larger than the {} limit",
        format_size(max_bytes)
    ))
}

fn require_regular(is_file: bool, is_dir: bool) -> io::Result<()> {
    if is_file {
        return Ok(());
    }
    Err(io::Error::other(if is_dir {
        "is a directory, not a regular file"
    } else {
        "not a regular file"
    }))
}

/// Open one component at a time from the root. `O_NOFOLLOW` alone covers only
/// the last component, and `openat2` isn't available everywhere.
#[cfg(unix)]
fn open_resolved(path: &Path) -> io::Result<File> {
    let (parents, file_name) = split_resolved(path)?;
    open_entry(&open_parent(&parents)?, file_name)
}

/// The directory names leading to `path`'s last component, and that component.
#[cfg(unix)]
// qual:allow(iosp) — Calls only standard path iterators while it checks each component.
fn split_resolved(path: &Path) -> io::Result<(Vec<&OsStr>, &OsStr)> {
    let mut components = path.components();
    let mut names = Vec::new();
    let mut resolved = components.next() == Some(Component::RootDir);
    for component in components {
        match component {
            Component::Normal(name) => names.push(name),
            _ => resolved = false,
        }
    }
    match names.pop() {
        Some(file_name) if resolved => Ok((names, file_name)),
        _ => Err(io::Error::other("not the resolved path of a regular file")),
    }
}

#[cfg(unix)]
// qual:allow(iosp) — Combining rustix flags and opening each name is one directory walk.
fn open_parent(names: &[&OsStr]) -> io::Result<OwnedFd> {
    // Search permission is enough to pass through a directory on Linux;
    // elsewhere this needs read permission.
    #[cfg(target_os = "linux")]
    const TRAVERSE: OFlags = OFlags::PATH;
    #[cfg(not(target_os = "linux"))]
    const TRAVERSE: OFlags = OFlags::RDONLY;
    let flags = TRAVERSE | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut parent = rustix::fs::open("/", flags, Mode::empty())?;
    for name in names {
        parent = openat(&parent, *name, flags, Mode::empty())?;
    }
    Ok(parent)
}

#[cfg(unix)]
// qual:allow(iosp) — Combining rustix flags, the type check and the open are one step.
fn open_entry(parent: &OwnedFd, name: &OsStr) -> io::Result<File> {
    // Merely opening a device can have effects, so look before opening. The
    // open file is checked again in case the entry changed in between.
    let stat = statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?;
    let kind = FileType::from_raw_mode(stat.st_mode);
    require_regular(kind.is_file(), kind.is_dir())?;
    // NONBLOCK keeps a FIFO swapped in here from waiting for a writer. What
    // it does for a device is up to the driver.
    let flags =
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC;
    Ok(openat(parent, name, flags, Mode::empty())?.into())
}

/// The standard library has no per-component equivalent for Windows, so this
/// checks only the last component.
#[cfg(not(unix))]
fn open_resolved(path: &Path) -> io::Result<File> {
    let metadata = std::fs::symlink_metadata(path)?;
    require_regular(metadata.is_file(), metadata.is_dir())?;
    let mut options = File::options();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    options.read(true).open(path)
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    const LIMIT: usize = 16;

    fn root() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        (dir, root)
    }

    fn failure(path: &Path) -> String {
        read_resolved(path, LIMIT).unwrap_err().to_string()
    }

    #[test]
    fn reads_up_to_the_limit_and_no_further() {
        let (_dir, root) = root();
        let file = root.join("file");
        for size in [0, LIMIT] {
            std::fs::write(&file, vec![0xff; size]).unwrap();
            assert_eq!(read_resolved(&file, LIMIT).unwrap(), vec![0xff; size]);
        }
        std::fs::write(&file, vec![0; LIMIT + 1]).unwrap();
        assert!(failure(&file).contains("limit"));
    }

    /// What the reader sees when a component is replaced after the allowlist
    /// check resolved the path.
    #[test]
    fn a_link_swapped_into_any_component_is_refused() {
        let (_dir, root) = root();
        let (_outside_dir, outside) = self::root();
        std::fs::write(outside.join("file"), b"secret").unwrap();
        let checked = root.join("sub").join("file");

        symlink(&outside, root.join("sub")).unwrap();
        assert_eq!(std::fs::read(&checked).unwrap(), b"secret");
        assert!(read_resolved(&checked, LIMIT).is_err());

        std::fs::remove_file(root.join("sub")).unwrap();
        std::fs::create_dir(root.join("sub")).unwrap();
        symlink(outside.join("file"), &checked).unwrap();
        assert!(read_resolved(&checked, LIMIT).is_err());
    }

    #[test]
    fn paths_that_are_not_resolved_are_refused() {
        assert!(read_resolved(Path::new("relative"), LIMIT).is_err());
        assert!(read_resolved(Path::new("/tmp/../etc/hostname"), LIMIT).is_err());
        assert!(read_resolved(Path::new("/"), LIMIT).is_err());
    }

    #[test]
    fn only_regular_files_are_opened() {
        let (_dir, root) = root();
        assert!(failure(&root).contains("directory"));
        // Nothing writes to the FIFO, so an ordinary open would hang here.
        let fifo = root.join("fifo");
        crate::server::search_input::make_fifo(&fifo);
        assert!(failure(&fifo).contains("regular file"));
        assert!(failure(Path::new("/dev/zero")).contains("regular file"));
    }
}
