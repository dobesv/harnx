// SPDX-License-Identifier: MIT OR Apache-2.0

use std::{
    fs,
    path::{Path, PathBuf},
};

#[cfg(unix)]
const PRIVATE_DIRECTORY_MODE: u32 = 0o700;
#[cfg(unix)]
const PRIVATE_FILE_MODE: u32 = 0o600;
#[cfg(unix)]
const GROUP_OTHER_PERMISSIONS: u32 = 0o077;

/// Run before opening the lock, sweeping residues, or fetching private objects.
/// Existing insecure roots are rejected, not chmodded: other users may already
/// hold directory/file descriptors, which restricting the root cannot revoke.
pub(super) fn prepare_root(path: &Path) -> anyhow::Result<PathBuf> {
    let path = std::path::absolute(path)?;
    #[cfg(unix)]
    let path = {
        let path = physical_parent(&path)?;
        prepare_unix(&path)?;
        path
    };
    #[cfg(not(unix))]
    {
        // Deployment must provision owner-only inheritable ACLs on the parent.
        // Unix mode bits are not an ACL validator on these platforms.
        fs::create_dir_all(&path)?;
        anyhow::ensure!(
            fs::symlink_metadata(&path)?.is_dir(),
            "cache root must be a directory, not a symlink"
        );
    }
    Ok(fs::canonicalize(path)?)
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
#[cfg(unix)]
// qual:allow(complexity, unsafe) reason: "libc::geteuid is a read-only identity query with no preconditions; avoid adding a dependency for this single syscall."
fn prepare_unix(path: &Path) -> anyhow::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    use std::path::Component;

    // SAFETY: geteuid has no preconditions and does not mutate process state.
    let uid = unsafe { libc::geteuid() };
    let mut current = PathBuf::new();
    let mut private_ancestor = false;
    for component in path.components() {
        anyhow::ensure!(
            component != Component::ParentDir,
            "cache path must not contain '..'"
        );
        current.push(component);
        match fs::DirBuilder::new()
            .mode(PRIVATE_DIRECTORY_MODE)
            .create(&current)
        {
            Ok(()) => (),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(error) => return Err(error.into()),
        }
        let metadata = fs::symlink_metadata(&current)?;
        anyhow::ensure!(
            metadata.is_dir(),
            "cache path must contain only directories, not symlinks"
        );
        if current == path {
            verify_private_root(&metadata, uid)?;
        } else {
            // Sticky shared parents (such as /tmp) prevent unrelated users from
            // replacing this user's child. Parent owners remain trusted operators.
            anyhow::ensure!(
                private_ancestor || metadata.mode() & 0o022 == 0 || metadata.mode() & 0o1000 != 0,
                "cache parent {} must not be group/other-writable unless sticky or beneath a private ancestor", current.display()
            );
            private_ancestor |=
                metadata.uid() == uid && metadata.mode() & GROUP_OTHER_PERMISSIONS == 0;
        }
    }
    Ok(())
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
    let file = options.open(root.join(".owner.lock"))?;
    anyhow::ensure!(
        file.metadata()?.is_file(),
        "cache ownership lock must be a regular file"
    );
    file.try_lock()
        .map_err(|_| anyhow::anyhow!("cache root already owned by another replica"))?;
    Ok(file)
}

#[cfg(unix)]
fn verify_private_root(metadata: &fs::Metadata, uid: u32) -> anyhow::Result<()> {
    use std::os::unix::fs::MetadataExt;
    anyhow::ensure!(
        metadata.uid() == uid,
        "cache root must be owned by the service user"
    );
    anyhow::ensure!(metadata.mode() & 0o777 == PRIVATE_DIRECTORY_MODE, "existing cache root must have mode 0700; stop service and provision a new private cache root");
    Ok(())
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    #[test]
    fn private_root_metadata_rejects_a_different_owner_and_all_nonprivate_modes() {
        let root = tempfile::tempdir().unwrap();
        fs::set_permissions(
            root.path(),
            fs::Permissions::from_mode(PRIVATE_DIRECTORY_MODE),
        )
        .unwrap();
        let metadata = fs::metadata(root.path()).unwrap();
        verify_private_root(&metadata, metadata.uid()).unwrap();
        // Predicate coverage only: no privilege to create a foreign-owned fixture.
        assert!(verify_private_root(&metadata, metadata.uid().wrapping_add(1)).is_err());
        for mode in [0o755, 0o750, 0o710, 0o701, 0o770, PRIVATE_FILE_MODE] {
            fs::set_permissions(root.path(), fs::Permissions::from_mode(mode)).unwrap();
            assert!(
                verify_private_root(&fs::metadata(root.path()).unwrap(), metadata.uid()).is_err()
            );
        }
        fs::set_permissions(
            root.path(),
            fs::Permissions::from_mode(PRIVATE_DIRECTORY_MODE),
        )
        .unwrap();
    }
}
