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

/// Creates `path` if it is missing and returns its canonical path. Run before opening the lock,
/// sweeping residues or fetching objects.
///
/// Missing ancestors are created normally. The root itself is created owner-only (0700 on Unix,
/// subject to the umask) because it holds private repository objects, but an existing root is
/// used as it is: its mode and owner are neither checked nor changed. Hardening a shared host is
/// the operator's job (see the deployment guide). A symlinked or non-directory root is refused,
/// so the canonical path names the directory itself; managed instance recognition
/// (`instances::ensure_not_managed`) depends on that.
pub(super) fn prepare_root(path: &Path) -> anyhow::Result<PathBuf> {
    let path = std::path::absolute(path)?;
    #[cfg(unix)]
    let path = physical_parent(&path)?;
    // Only a filesystem root has no parent, and creating it is a no-op.
    fs::create_dir_all(path.parent().unwrap_or(&path))?;
    create_private_dir(&path)?;
    anyhow::ensure!(
        fs::symlink_metadata(&path)?.is_dir(),
        "cache root {} must be a directory, not a symlink or file",
        path.display()
    );
    Ok(fs::canonicalize(path)?)
}

/// Creates one directory, owner-only on Unix. An existing entry is left for the caller to judge.
fn create_private_dir(path: &Path) -> std::io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(PRIVATE_DIRECTORY_MODE);
    }
    match builder.create(path) {
        Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => Err(error),
        _ => Ok(()),
    }
}

/// Resolve operator-selected parent aliases (not the root itself), such as
/// macOS /var -> /private/var. All later cache access uses this physical path.
#[cfg(unix)]
// qual:allow(iosp) — Resolving a missing parent recurses until an existing physical ancestor is found, then appends each missing component without creating it.
fn physical_parent(path: &Path) -> anyhow::Result<PathBuf> {
    anyhow::ensure!(
        !path
            .components()
            .any(|c| c == std::path::Component::ParentDir),
        "cache path must not contain '..'"
    );
    let Some(parent) = path.parent() else {
        return Ok(path.to_owned());
    };
    let parent = match fs::canonicalize(parent) {
        Ok(parent) => parent,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => physical_parent(parent)?,
        Err(error) => return Err(error.into()),
    };
    Ok(parent.join(
        path.file_name()
            .ok_or_else(|| anyhow::anyhow!("invalid cache root"))?,
    ))
}

pub(super) fn lock_root(root: &Path) -> anyhow::Result<fs::File> {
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
    let file = options.open(root.join(".owner.lock"))?;
    anyhow::ensure!(
        file.metadata()?.is_file(),
        "cache ownership lock must be a regular file"
    );
    file.try_lock()
        .map_err(|_| anyhow::anyhow!("cache root already owned by another replica"))?;
    Ok(file)
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};

    fn mode(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().mode() & 0o777
    }

    /// A non-sticky, group-writable parent with no owner-private ancestor: the layout the old
    /// ancestor rule refused.
    fn shared_parent() -> tempfile::TempDir {
        let dir = tempfile::Builder::new().tempdir_in("/tmp").unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o775)).unwrap();
        dir
    }

    #[test]
    fn new_root_is_created_private_under_a_shared_parent() {
        let parent = shared_parent();
        let root = prepare_root(&parent.path().join("missing/cache")).unwrap();
        assert_eq!(
            root,
            fs::canonicalize(parent.path().join("missing/cache")).unwrap()
        );
        // 0700 survives any umask that leaves the owner bits alone (022, 002 and so on).
        assert_eq!(mode(&root), 0o700);
        assert_eq!(mode(parent.path()), 0o775);
    }

    #[test]
    fn existing_root_keeps_its_mode() {
        let parent = shared_parent();
        let root = parent.path().join("cache");
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o775)).unwrap();
        assert_eq!(
            prepare_root(&root).unwrap(),
            fs::canonicalize(&root).unwrap()
        );
        assert_eq!(mode(&root), 0o775);
    }

    #[test]
    fn symlinked_or_non_directory_roots_are_refused() {
        let parent = shared_parent();
        let target = parent.path().join("target");
        fs::create_dir(&target).unwrap();
        let link = parent.path().join("link");
        symlink(&target, &link).unwrap();
        let error = prepare_root(&link).unwrap_err();
        assert!(error.to_string().contains("not a symlink"), "{error}");
        let file = parent.path().join("file");
        fs::write(&file, b"x").unwrap();
        assert!(prepare_root(&file).is_err());
        assert!(prepare_root(&parent.path().join("a/../b")).is_err());
    }
}
