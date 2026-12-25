// SPDX-License-Identifier: MIT OR Apache-2.0

use std::{
    fs,
    path::{Path, PathBuf},
};

#[cfg(unix)]
const PRIVATE_DIRECTORY_MODE: u32 = 0o700;
#[cfg(unix)]
const PRIVATE_FILE_MODE: u32 = 0o600;
/// `FILE_FLAG_OPEN_REPARSE_POINT` from winbase.h: open a symlink or junction itself, the
/// Windows counterpart of `O_NOFOLLOW`.
#[cfg(windows)]
pub(super) const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

/// Creates the cache root if it is missing, resolves symlinks at the root or in any ancestor,
/// and requires the result to be a directory. Run before sweeping residues,
/// or fetching objects.
///
/// Nothing here checks or changes the mode or owner of an existing path: group-writable
/// ancestors, a pre-created `0775` root and symlinked paths are used as they are. Keeping the
/// cache away from other users is the operator's job; see the "Cache filesystem permissions"
/// section of `docs/deployment/review.md`. A root this function creates gets `0700`.
pub(super) fn prepare_root(path: &Path) -> anyhow::Result<PathBuf> {
    let path = std::path::absolute(path)?;
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(PRIVATE_DIRECTORY_MODE);
    }
    match builder.create(&path) {
        Ok(()) => (),
        // A regular file at the root path also reports AlreadyExists; the directory check
        // below turns that into the real error.
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => (),
        Err(error) => return Err(error.into()),
    }
    let root = fs::canonicalize(&path)?;
    anyhow::ensure!(
        fs::metadata(&root)?.is_dir(),
        "cache root {} must be a directory",
        root.display()
    );
    Ok(root)
}

/// Opens (creating if needed) a lock file without following a link at its name, and requires
/// a regular file. The parent directory must already be checked by the caller.
pub(crate) fn open_lock_file(path: &Path) -> std::io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(PRIVATE_FILE_MODE)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("lock must be a regular file"));
    }
    Ok(file)
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    fn mode(path: &Path, bits: u32) {
        fs::set_permissions(path, fs::Permissions::from_mode(bits)).unwrap();
    }

    #[test]
    fn created_root_is_private_and_existing_modes_are_left_alone() {
        let base = tempfile::tempdir().unwrap();
        mode(base.path(), 0o777);
        let created = prepare_root(&base.path().join("a/b/root")).unwrap();
        assert_eq!(
            fs::metadata(&created).unwrap().permissions().mode() & 0o777,
            0o700
        );

        let existing = base.path().join("shared");
        fs::create_dir(&existing).unwrap();
        mode(&existing, 0o775);
        let root = prepare_root(&existing).unwrap();
        assert_eq!(root, fs::canonicalize(&existing).unwrap());
        assert_eq!(
            fs::metadata(&root).unwrap().permissions().mode() & 0o777,
            0o775
        );
    }

    #[test]
    fn symlinked_root_and_ancestor_resolve_to_the_physical_directory() {
        let base = tempfile::tempdir().unwrap();
        let target = base.path().join("target");
        fs::create_dir(&target).unwrap();
        symlink(&target, base.path().join("link")).unwrap();
        let target = fs::canonicalize(&target).unwrap();
        assert_eq!(prepare_root(&base.path().join("link")).unwrap(), target);
        assert_eq!(
            prepare_root(&base.path().join("link/nested")).unwrap(),
            target.join("nested")
        );
    }

    #[test]
    fn a_regular_file_is_not_a_root() {
        let base = tempfile::tempdir().unwrap();
        let file = base.path().join("file");
        fs::write(&file, b"x").unwrap();
        let error = prepare_root(&file).unwrap_err();
        assert!(error.to_string().contains("must be a directory"), "{error}");
    }

    #[test]
    fn lock_file_is_not_followed_through_a_symlink() {
        let base = tempfile::tempdir().unwrap();
        let sentinel = base.path().join("sentinel");
        fs::write(&sentinel, b"keep").unwrap();
        let lock = base.path().join(".maintenance.lock");
        symlink(&sentinel, &lock).unwrap();
        assert!(open_lock_file(&lock).is_err());
        assert_eq!(fs::read(&sentinel).unwrap(), b"keep");
        // A dangling link is not created through either.
        let dangling = base.path().join("dangling.lock");
        symlink(base.path().join("absent"), &dangling).unwrap();
        assert!(open_lock_file(&dangling).is_err());
        assert!(!base.path().join("absent").exists());
    }

    // qual:allow(unsafe) — mkfifo on a NUL-terminated path the test owns.
    #[test]
    fn lock_file_must_be_a_regular_file() {
        let base = tempfile::tempdir().unwrap();
        // A FIFO opens without blocking because of O_NONBLOCK, then fails the file check.
        let fifo = base.path().join("fifo.lock");
        let name = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        // SAFETY: `name` is a valid NUL-terminated path for the duration of the call.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let error = open_lock_file(&fifo).unwrap_err();
        assert!(error.to_string().contains("regular file"), "{error}");
        let directory = base.path().join("dir.lock");
        fs::create_dir(&directory).unwrap();
        assert!(open_lock_file(&directory).is_err());

        let file = base.path().join("ok.lock");
        open_lock_file(&file).unwrap();
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}
