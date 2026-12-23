//! A directory entry can change after the walk and before either grep read.
use super::{
    internal_error, invalid_params, ErrorData, PathBuf, ResolvedAllowlist, SEARCH_FILE_MAX_BYTES,
};
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

/// An allowlist keeps a grant's original spelling, including symlinks. Open
/// the resolved root so the no-symlink rule applies only below that boundary.
pub(super) fn canonical_root(
    path: &Path,
    allowlist: &ResolvedAllowlist,
) -> Result<PathBuf, ErrorData> {
    let resolved = path
        .canonicalize()
        .map_err(|err| internal_error(format!("cannot resolve search path: {err}")))?;
    if !allowlist.contains_read(&resolved) {
        return Err(invalid_params("search path is no longer allowed"));
    }
    Ok(resolved)
}

#[cfg(unix)]
// qual:allow(iosp) — Combining rustix flags is one open policy. Mode::empty() is a rustix constructor, not a call into the workspace.
fn open_input(path: &Path) -> io::Result<File> {
    use rustix::fs::{Mode, OFlags};
    // Do not wait for a writer if a regular file was replaced with a FIFO.
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK | OFlags::NOFOLLOW;
    #[cfg(target_os = "linux")]
    {
        use rustix::fs::{openat2, ResolveFlags, CWD};
        use rustix::io::Errno;
        // The root is canonical. Reject swapped links in ancestor directories
        // too when the kernel and sandbox allow openat2.
        match openat2(CWD, path, flags, Mode::empty(), ResolveFlags::NO_SYMLINKS) {
            Err(Errno::NOSYS | Errno::PERM) => {}
            result => return Ok(result?.into()),
        }
    }
    Ok(rustix::fs::open(path, flags, Mode::empty())?.into())
}

#[cfg(not(unix))]
fn open_input(path: &Path) -> io::Result<File> {
    let mut options = File::options();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    options.read(true).open(path)
}

pub(super) fn read_regular(path: &Path) -> io::Result<Vec<u8>> {
    let file = open_input(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    if meta.len() > SEARCH_FILE_MAX_BYTES {
        return Err(io::Error::other("file too large to search"));
    }
    let mut content = Vec::with_capacity(meta.len() as usize + 1);
    file.take(SEARCH_FILE_MAX_BYTES + 1)
        .read_to_end(&mut content)?;
    if content.len() as u64 > SEARCH_FILE_MAX_BYTES {
        return Err(io::Error::other("file grew too large to search"));
    }
    Ok(content)
}

/// Creates a named pipe for a test.
///
/// rustix leaves `mkfifoat` out on macOS, so this runs the system's `mkfifo`.
#[cfg(all(test, unix))]
pub(super) fn make_fifo(path: &Path) {
    let status = std::process::Command::new("mkfifo")
        .arg(path)
        .status()
        .expect("run mkfifo");
    assert!(status.success(), "mkfifo {}: {status}", path.display());
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;

    #[test]
    fn grep_open_rejects_replaced_files_without_waiting_for_a_writer() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let file = root.join("entry");
        std::fs::write(&file, "original").unwrap();
        assert_eq!(read_regular(&file).unwrap(), b"original");
        let moved = root.join("moved");
        std::fs::rename(&file, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, &file).unwrap();
        assert!(read_regular(&file).is_err());
        std::fs::remove_file(&file).unwrap();
        make_fifo(&file);
        assert!(read_regular(&file)
            .unwrap_err()
            .to_string()
            .contains("regular file"));
    }
}
