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
/// `FILE_FLAG_OPEN_REPARSE_POINT` from winbase.h: open a symlink or junction itself, the
/// Windows counterpart of `O_NOFOLLOW`.
#[cfg(windows)]
pub(super) const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

/// Run before opening the lock, sweeping residues, or fetching private objects.
/// Existing insecure roots are rejected, not chmodded: other users may already
/// hold directory/file descriptors, which restricting the root cannot revoke.
pub(super) fn prepare_root(path: &Path) -> anyhow::Result<PathBuf> {
    prepare_root_trusting(path, None)
}

/// Like [`prepare_root`], but also accepts `owned` as a group-writable ancestor when only the
/// service user can write it: the user owns it, it is not other-writable, and its group is the
/// user's private group (see [`owned_base_is_trusted`]). This is the user's own OS cache
/// directory, which is `0775` under the user-private-group umask `002` common on Linux.
/// Everything created below it must still be private, so the first child becomes the private
/// ancestor; other ancestors follow the normal rule. Off Unix, `owned` changes nothing.
pub(crate) fn prepare_root_in_owned(path: &Path, owned: &Path) -> anyhow::Result<PathBuf> {
    #[cfg(unix)]
    return prepare_root_trusting(path, Some(&physical_dir(owned)?));
    #[cfg(not(unix))]
    {
        let _ = owned;
        prepare_root(path)
    }
}

/// The physical path `prepare_unix` will walk for `path`, whether or not it exists yet.
#[cfg(unix)]
// qual:allow(iosp) — Only a missing directory falls back to resolving its existing parent; other errors propagate.
fn physical_dir(path: &Path) -> anyhow::Result<PathBuf> {
    let path = std::path::absolute(path)?;
    match fs::canonicalize(&path) {
        Ok(path) => Ok(path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => physical_parent(&path),
        Err(error) => Err(error.into()),
    }
}

/// Ownership and mode of one directory, as the trust rule sees it.
#[cfg(unix)]
#[derive(Clone, Copy)]
struct DirOwner {
    uid: u32,
    gid: u32,
    mode: u32,
}

/// Whether the user's OS cache directory may stand in for a private ancestor.
///
/// A 0700 child does not protect itself: anyone who can write its parent can rename it away and
/// put their own tree in its place, and the cache, lock and cleanup code all work by path. So
/// the owned base is trusted only when nobody but the service user can write it: other-write is
/// never allowed, and group-write only when the group is `private_group`, the user's own
/// user-private group (see [`user_private_group`]). Anything else needs `--cache-root`.
#[cfg(unix)]
const GROUP_WRITE: u32 = 0o020;
#[cfg(unix)]
const OTHER_WRITE: u32 = 0o002;
#[cfg(unix)]
const STICKY: u32 = 0o1000;

#[cfg(unix)]
fn owned_base_is_trusted(dir: DirOwner, uid: u32, private_group: Option<u32>) -> bool {
    dir.uid == uid
        && dir.mode & OTHER_WRITE == 0
        && (dir.mode & GROUP_WRITE == 0 || Some(dir.gid) == private_group)
}

fn prepare_root_trusting(path: &Path, owned: Option<&Path>) -> anyhow::Result<PathBuf> {
    let path = std::path::absolute(path)?;
    #[cfg(unix)]
    let path = {
        let path = physical_parent(&path)?;
        prepare_unix(&path, owned)?;
        path
    };
    #[cfg(not(unix))]
    let _ = owned;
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
fn prepare_unix(path: &Path, owned: Option<&Path>) -> anyhow::Result<()> {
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
            let is_owned = owned == Some(current.as_path());
            let dir = DirOwner {
                uid: metadata.uid(),
                gid: metadata.gid(),
                mode: metadata.mode(),
            };
            let trusted_owned =
                is_owned && owned_base_is_trusted(dir, uid, user_private_group(uid));
            let allowed = private_ancestor
                || trusted_owned
                || metadata.mode() & (GROUP_WRITE | OTHER_WRITE) == 0
                || metadata.mode() & STICKY != 0;
            anyhow::ensure!(
                allowed || !is_owned,
                "cache directory {} is writable by users other than you (its group is not your private group); pass --cache-root with a directory only you can write",
                current.display()
            );
            anyhow::ensure!(
                allowed,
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

/// The service user's primary group, if it is a user-private group: named after the user and
/// listing no other members. Linux distributions create one per user (`useradd` with
/// `USERGROUPS_ENAB`) and pair it with umask `002`, which leaves `~/.cache` group-writable.
/// Another account could still use this gid as its own primary group in the passwd database;
/// that is not checked, because doing so means enumerating every account. Nothing creates such
/// an account by default, and an administrator who does can already act as the user.
#[cfg(unix)]
// qual:allow(unsafe) — getegid, which has no preconditions.
fn user_private_group(uid: u32) -> Option<u32> {
    // SAFETY: getegid has no preconditions and does not mutate process state.
    let gid = unsafe { libc::getegid() };
    let user = user_name(uid)?;
    group_is_private(gid, &user).then_some(gid)
}

#[cfg(unix)]
const NSS_BUFFER_START: usize = 1024;
#[cfg(unix)]
const NSS_BUFFER_MAX: usize = 1 << 20;

/// Runs a reentrant NSS lookup, doubling the scratch buffer on `ERANGE`. `lookup` gets the
/// buffer and returns the status code plus whatever it read out of the buffer.
#[cfg(unix)]
fn with_nss_buffer<T>(
    mut lookup: impl FnMut(&mut [libc::c_char]) -> (i32, Option<T>),
) -> Option<T> {
    let mut buffer = vec![0 as libc::c_char; NSS_BUFFER_START];
    loop {
        let (status, value) = lookup(&mut buffer);
        if status == libc::ERANGE && buffer.len() < NSS_BUFFER_MAX {
            buffer.resize(buffer.len() * 2, 0);
            continue;
        }
        return if status == 0 { value } else { None };
    }
}

#[cfg(unix)]
// qual:allow(unsafe) — getpwuid_r with a buffer owned by with_nss_buffer; the name is copied out before the buffer is reused.
fn user_name(uid: u32) -> Option<std::ffi::CString> {
    with_nss_buffer(|buffer| {
        // SAFETY: zeroed passwd is a valid out-parameter; every pointer is valid for the
        // buffer's length, and pw_name points into buffer, NUL-terminated, on success.
        unsafe {
            let mut entry: libc::passwd = std::mem::zeroed();
            let mut result = std::ptr::null_mut();
            let status = libc::getpwuid_r(
                uid,
                &mut entry,
                buffer.as_mut_ptr(),
                buffer.len(),
                &mut result,
            );
            let name = (status == 0 && !result.is_null() && !entry.pw_name.is_null())
                .then(|| std::ffi::CStr::from_ptr(entry.pw_name).to_owned());
            (status, name)
        }
    })
}

#[cfg(unix)]
// qual:allow(complexity, unsafe) — getgrgid_r plus a walk of the NULL-terminated gr_mem array, read while with_nss_buffer's buffer is alive.
fn group_is_private(gid: u32, user: &std::ffi::CStr) -> bool {
    with_nss_buffer(|buffer| {
        // SAFETY: as in user_name; gr_name and the NULL-terminated gr_mem array point into
        // buffer on success and are read before this closure returns.
        unsafe {
            let mut entry: libc::group = std::mem::zeroed();
            let mut result = std::ptr::null_mut();
            let status = libc::getgrgid_r(
                gid,
                &mut entry,
                buffer.as_mut_ptr(),
                buffer.len(),
                &mut result,
            );
            if status != 0 || result.is_null() || entry.gr_name.is_null() {
                return (status, None);
            }
            let mut members_are_user = true;
            let mut member = entry.gr_mem;
            while !member.is_null() && !(*member).is_null() {
                members_are_user &= std::ffi::CStr::from_ptr(*member) == user;
                member = member.add(1);
            }
            (
                status,
                Some(std::ffi::CStr::from_ptr(entry.gr_name) == user && members_are_user),
            )
        }
    })
    .unwrap_or(false)
}

/// Test hook: whether a directory with group `gid` counts as in the user's private group, so
/// tests expect what this host's layout (setgid `/tmp`, shared primary groups) really produces.
#[cfg(test)]
#[cfg(unix)]
// qual:allow(unsafe) — geteuid, which has no preconditions.
pub(crate) fn is_user_private_group(gid: u32) -> bool {
    // SAFETY: geteuid has no preconditions.
    user_private_group(unsafe { libc::geteuid() }) == Some(gid)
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

    #[test]
    fn owned_base_needs_only_the_user_able_to_write_it() {
        let uid = 1000;
        let upg = Some(1000);
        let dir = |uid, gid, mode| DirOwner { uid, gid, mode };
        // Accepted: Ubuntu's ~/.cache under umask 002, and any base not group/other-writable.
        assert!(owned_base_is_trusted(dir(uid, 1000, 0o775), uid, upg));
        assert!(owned_base_is_trusted(dir(uid, 1000, 0o2775), uid, upg));
        assert!(owned_base_is_trusted(dir(uid, 50, 0o755), uid, None));
        // Rejected: a shared group, no private group, other-writable, or someone else's dir.
        assert!(!owned_base_is_trusted(dir(uid, 100, 0o775), uid, upg));
        assert!(!owned_base_is_trusted(dir(uid, 1000, 0o775), uid, None));
        assert!(!owned_base_is_trusted(dir(uid, 1000, 0o777), uid, upg));
        assert!(!owned_base_is_trusted(dir(uid, 1000, 0o757), uid, upg));
        assert!(!owned_base_is_trusted(dir(1001, 1000, 0o755), uid, upg));
    }

    #[test]
    fn other_writable_owned_base_is_rejected_with_a_cache_root_hint() {
        let base = tempfile::tempdir_in("/tmp").unwrap();
        fs::set_permissions(base.path(), fs::Permissions::from_mode(0o777)).unwrap();
        let error = prepare_root_in_owned(&base.path().join("app"), base.path()).unwrap_err();
        assert!(error.to_string().contains("--cache-root"), "{error}");
    }
}
