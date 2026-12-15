// SPDX-License-Identifier: MIT OR Apache-2.0

//! Per-process cache roots for local mode.
//!
//! Several local instances (one per harnx session) share one parent directory. Each claims a
//! fresh `i-<random>` child while holding the parent's `.instances.lock`, keeps that lock until
//! its cache has taken the child's `.owner.lock`, and only then removes siblings whose owner lock
//! is free. A sibling between creating its directory and locking it still holds the parent lock,
//! so no scavenger can see its directory unowned.

use anyhow::Context;
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// Path of the instances parent below a local-mode cache base.
pub const MANAGED_PARENT: [&str; 2] = ["harnx-review", "instances"];
const PARENT_LOCK: &str = ".instances.lock";
const OWNER_LOCK: &str = ".owner.lock";
const INSTANCE_PREFIX: &str = "i-";
/// Bytes of randomness in an instance name; the name carries them as lowercase hex.
const INSTANCE_ID_BYTES: usize = 8;
const LOCK_POLL: Duration = Duration::from_millis(50);

/// A claimed instance root. Holds the parent lock until [`InstanceClaim::finish`] or drop.
pub struct InstanceClaim {
    parent: PathBuf,
    root: PathBuf,
    _parent_lock: fs::File,
}

impl InstanceClaim {
    /// Locks `parent` (waiting up to `wait`) and creates a new private instance directory.
    /// `owned_base`, when given, is an ancestor of `parent` (the local-mode cache base) that may
    /// be group-writable for the user's private group; see `privacy::prepare_root_in_owned`.
    pub fn claim(parent: &Path, owned_base: Option<&Path>, wait: Duration) -> anyhow::Result<Self> {
        let prepare = |path: &Path| match owned_base {
            Some(base) => super::privacy::prepare_root_in_owned(path, base),
            None => super::privacy::prepare_root(path),
        };
        let parent = prepare(parent)?;
        let lock = lock_parent(&parent, wait)?;
        let name = format!("{INSTANCE_PREFIX}{}", random_suffix()?);
        let root = prepare(&parent.join(name))?;
        Ok(Self {
            parent,
            root,
            _parent_lock: lock,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Call after the cache at [`Self::root`] holds its owner lock. Removes dead siblings, then
    /// releases the parent lock. Returns how many sibling directories were removed.
    // qual:allow(iosp) — Scan loop: each entry is filtered, probed and removed, with failures reported inline.
    pub fn finish(self) -> anyhow::Result<usize> {
        let mut removed = 0;
        for entry in fs::read_dir(&self.parent)? {
            let entry = entry?;
            let path = entry.path();
            if path == self.root || !is_instance_dir(&entry)? {
                continue;
            }
            match owner_lock_free(&path) {
                // A failed removal leaves the directory for the next startup to retry.
                Ok(true) => match remove_tree(&path) {
                    Ok(()) => removed += 1,
                    Err(error) => eprintln!(
                        "harnx-review: could not remove stale cache instance {}: {error}; the next start retries",
                        path.display()
                    ),
                },
                Ok(false) => (),
                Err(error) => eprintln!(
                    "harnx-review: could not tell whether cache instance {} is in use: {error}; leaving it (remove it manually once no harnx-review uses it)",
                    path.display()
                ),
            }
        }
        Ok(removed)
    }
}

/// Removes a dead instance. Git marks pack files read-only, which Windows refuses to delete,
/// so a failed first attempt clears the read-only attribute below `path` and retries.
// qual:allow(iosp) — Two-step retry; the branch picks whether to clear attributes first.
fn remove_tree(path: &Path) -> std::io::Result<()> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(_) if cfg!(windows) => {
            make_writable(path)?;
            fs::remove_dir_all(path)
        }
        Err(error) => Err(error),
    }
}

/// Clears read-only bits below `path` without following symlinks or junctions.
// qual:allow(iosp) — Recursion over directory entries; each entry is either descended into or made writable.
fn make_writable(path: &Path) -> std::io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.is_symlink() {
        return Ok(());
    }
    if metadata.is_dir() {
        for entry in fs::read_dir(path)? {
            make_writable(&entry?.path())?;
        }
    }
    let mut permissions = metadata.permissions();
    if permissions.readonly() {
        // Unix would make the file writable by everyone; remove_tree only calls this on Windows.
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        fs::set_permissions(path, permissions)?;
    }
    Ok(())
}

/// Refuses an explicitly chosen cache root that a local-mode instance could have generated.
/// Such a root would take its `.owner.lock` without the parent lock, so a scavenger that has
/// just probed the lock as free could still delete it. `root` must be the resolved physical path.
pub(crate) fn ensure_not_managed(root: &Path) -> anyhow::Result<()> {
    let generated = root
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(is_instance_name);
    let in_parent = root
        .parent()
        .is_some_and(|parent| parent.ends_with(MANAGED_PARENT.iter().collect::<PathBuf>()));
    anyhow::ensure!(
        !(generated && in_parent),
        "cache root {} is a local-mode instance directory, which other instances may remove; pass a --cache-root outside {}",
        root.display(),
        root.parent().unwrap_or(root).display()
    );
    Ok(())
}

fn is_instance_dir(entry: &fs::DirEntry) -> anyhow::Result<bool> {
    let named = entry.file_name().to_str().is_some_and(is_instance_name);
    // file_type() does not follow symlinks, so a planted link is never traversed.
    Ok(named && entry.file_type()?.is_dir())
}

/// Only names [`InstanceClaim::claim`] generates, so other `i-*` entries are never removed.
fn is_instance_name(name: &str) -> bool {
    name.strip_prefix(INSTANCE_PREFIX).is_some_and(|id| {
        id.len() == INSTANCE_ID_BYTES * 2
            && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}

/// True when no live process owns the directory. A missing lock file means its creator died
/// before locking: under the parent lock no live sibling can be in that window.
/// Any other error leaves the caller unable to judge, so it keeps the directory.
fn owner_lock_free(dir: &Path) -> std::io::Result<bool> {
    match open_lock(&dir.join(OWNER_LOCK), false) {
        Ok(file) => lock_acquired(file.try_lock()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error),
    }
}

/// Only a successful lock proves the owner exited and only contention proves it's alive; any
/// other lock error (say, a filesystem without locking) is passed on rather than read as free.
/// The parent-lock loop reads the same result as "acquired" and retries only on contention.
fn lock_acquired(probe: Result<(), fs::TryLockError>) -> std::io::Result<bool> {
    match probe {
        Ok(()) => Ok(true),
        Err(fs::TryLockError::WouldBlock) => Ok(false),
        Err(fs::TryLockError::Error(error)) => Err(error),
    }
}

fn lock_parent(parent: &Path, wait: Duration) -> anyhow::Result<fs::File> {
    let file = open_lock(&parent.join(PARENT_LOCK), true)?;
    anyhow::ensure!(
        file.metadata()?.is_file(),
        "instance lock must be a regular file"
    );
    let deadline = Instant::now() + wait;
    loop {
        // Only contention is worth retrying; a permanent error (say, a filesystem without
        // locking) would otherwise surface as a misleading timeout.
        let acquired = lock_acquired(file.try_lock()).with_context(|| {
            format!(
                "locking the local cache instance lock {}",
                parent.join(PARENT_LOCK).display()
            )
        })?;
        if acquired {
            return Ok(file);
        }
        anyhow::ensure!(
            Instant::now() < deadline,
            "timed out waiting for the local cache instance lock in {}",
            parent.display()
        );
        std::thread::sleep(LOCK_POLL);
    }
}

#[cfg(unix)]
const OWNER_READ_WRITE: u32 = 0o600;

fn open_lock(path: &Path, create: bool) -> std::io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options
        .read(true)
        .write(true)
        .create(create)
        .truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(OWNER_READ_WRITE)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        // Open a planted symlink or junction itself rather than its target; the regular-file
        // check after opening then rejects it.
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(super::privacy::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    options.open(path)
}

fn random_suffix() -> anyhow::Result<String> {
    use ring::rand::{SecureRandom, SystemRandom};
    let mut bytes = [0u8; INSTANCE_ID_BYTES];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| anyhow::anyhow!("random instance id unavailable"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;

    fn private_parent() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("instances");
        (dir, parent)
    }

    fn own(root: &Path) -> fs::File {
        let file = open_lock(&root.join(OWNER_LOCK), true).unwrap();
        file.try_lock().unwrap();
        file
    }

    #[test]
    fn dead_instances_are_removed_and_live_ones_kept() {
        let (_dir, parent) = private_parent();
        let live = InstanceClaim::claim(&parent, None, Duration::from_secs(1)).unwrap();
        let live_root = live.root().to_owned();
        let _owner = own(&live_root);
        assert_eq!(live.finish().unwrap(), 0);

        let dead = InstanceClaim::claim(&parent, None, Duration::from_secs(1)).unwrap();
        let dead_root = dead.root().to_owned();
        drop(own(&dead_root)); // lock released: the process exited
        dead.finish().unwrap();
        let unlocked = InstanceClaim::claim(&parent, None, Duration::from_secs(1)).unwrap();
        let unlocked_root = unlocked.root().to_owned(); // never took its owner lock
        drop(unlocked);
        fs::create_dir(parent.join("unrelated")).unwrap();

        let next = InstanceClaim::claim(&parent, None, Duration::from_secs(1)).unwrap();
        let next_root = next.root().to_owned();
        let _next_owner = own(&next_root);
        assert_eq!(next.finish().unwrap(), 2);
        assert!(live_root.is_dir());
        assert!(next_root.is_dir());
        assert!(!dead_root.exists());
        assert!(!unlocked_root.exists());
        assert!(parent.join("unrelated").is_dir());
    }

    #[test]
    fn sibling_between_create_and_owner_lock_is_never_scavenged() {
        let (_dir, parent) = private_parent();
        // A created its directory but has not taken its owner lock yet.
        let first = InstanceClaim::claim(&parent, None, Duration::from_secs(1)).unwrap();
        let first_root = first.root().to_owned();
        assert!(!first_root.join(OWNER_LOCK).exists());

        let (tx, rx) = std::sync::mpsc::channel();
        let second_parent = parent.clone();
        let second = std::thread::spawn(move || {
            let claim =
                InstanceClaim::claim(&second_parent, None, Duration::from_secs(10)).unwrap();
            tx.send(()).unwrap();
            let _owner = own(claim.root());
            claim.finish().unwrap()
        });
        // B must wait for A's parent lock instead of scanning A's unowned directory.
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
        assert!(first_root.is_dir());

        let _first_owner = own(&first_root);
        first.finish().unwrap();
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(second.join().unwrap(), 0);
        assert!(first_root.is_dir());
    }

    #[test]
    fn claim_times_out_while_parent_is_held() {
        let (_dir, parent) = private_parent();
        let _held = InstanceClaim::claim(&parent, None, Duration::from_secs(1)).unwrap();
        let error = InstanceClaim::claim(&parent, None, Duration::from_millis(100))
            .err()
            .unwrap();
        assert!(error.to_string().contains("instance lock"), "{error}");
    }

    /// A user cache dir that is group-writable (user-private-group umask 002) under a sticky,
    /// shared /tmp, so no private ancestor exists above it.
    fn group_writable_base() -> tempfile::TempDir {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::Builder::new().tempdir_in("/tmp").unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o775)).unwrap();
        dir
    }

    /// The base's group is whatever this host gives new directories in `/tmp` (setgid `/tmp`
    /// inherits its group), so expectations follow that rather than the process's primary group.
    fn base_in_private_group(base: &tempfile::TempDir) -> bool {
        use std::os::unix::fs::MetadataExt;
        let gid = fs::metadata(base.path()).unwrap().gid();
        super::super::privacy::is_user_private_group(gid)
    }

    #[test]
    fn owned_group_writable_cache_base_gets_a_private_child() {
        use std::os::unix::fs::MetadataExt;
        let base = group_writable_base();
        let parent = base.path().join("harnx-review").join("instances");
        // The normal rule (explicit --cache-root, hosted mode) still rejects this layout.
        let error = InstanceClaim::claim(&parent, None, Duration::from_secs(1))
            .err()
            .unwrap();
        assert!(
            error.to_string().contains("group/other-writable"),
            "{error}"
        );

        let owned = InstanceClaim::claim(&parent, Some(base.path()), Duration::from_secs(1));
        if !base_in_private_group(&base) {
            // Group-write is only safe when the group is the user's own; otherwise say how out.
            let error = owned.err().unwrap();
            assert!(error.to_string().contains("--cache-root"), "{error}");
            return;
        }
        let claim = owned.unwrap();
        let app = fs::metadata(base.path().join("harnx-review")).unwrap();
        assert_eq!(app.mode() & 0o777, 0o700);
        let _owner = own(claim.root());
        assert_eq!(claim.finish().unwrap(), 0);
    }

    #[test]
    fn group_writable_child_of_owned_base_is_still_rejected() {
        use std::os::unix::fs::PermissionsExt;
        let base = group_writable_base();
        let app = base.path().join("harnx-review");
        fs::create_dir(&app).unwrap();
        fs::set_permissions(&app, fs::Permissions::from_mode(0o775)).unwrap();
        let error = InstanceClaim::claim(
            &app.join("instances"),
            Some(base.path()),
            Duration::from_secs(1),
        )
        .err()
        .unwrap();
        // Without a user-private group the base itself is refused first.
        let expected = if base_in_private_group(&base) {
            "group/other-writable"
        } else {
            "--cache-root"
        };
        assert!(error.to_string().contains(expected), "{error}");
    }

    #[test]
    fn only_generated_instance_names_are_scavenged() {
        let (_dir, parent) = private_parent();
        let claim = InstanceClaim::claim(&parent, None, Duration::from_secs(1)).unwrap();
        let generated = claim
            .root()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        assert!(is_instance_name(&generated), "{generated}");
        let foreign = [
            "i-data",
            "i-0123456789abcde",
            "i-0123456789abcdef0",
            "i-0123456789ABCDEF",
            "x-0123456789abcdef",
        ];
        for name in foreign {
            assert!(!is_instance_name(name), "{name}");
            fs::create_dir(parent.join(name)).unwrap();
        }
        let _owner = own(claim.root());
        assert_eq!(claim.finish().unwrap(), 0);
        for name in foreign {
            assert!(parent.join(name).is_dir(), "{name}");
        }
    }

    #[test]
    fn only_generated_roots_in_a_managed_parent_are_reserved() {
        let parent: PathBuf = ["/cache", "harnx-review", "instances"].iter().collect();
        let error = ensure_not_managed(&parent.join("i-0123456789abcdef"))
            .err()
            .unwrap();
        assert!(error.to_string().contains("--cache-root"), "{error}");
        for allowed in [
            parent.join("i-data"),
            parent.join("i-0123456789ABCDEF"),
            parent.clone(),
            PathBuf::from("/cache/instances/i-0123456789abcdef"),
            PathBuf::from("/cache/other/i-0123456789abcdef"),
            PathBuf::from("/cache/review-cache"),
        ] {
            ensure_not_managed(&allowed).unwrap();
        }
    }

    #[test]
    fn only_lock_contention_counts_as_a_live_owner() {
        assert!(lock_acquired(Ok(())).unwrap());
        assert!(!lock_acquired(Err(fs::TryLockError::WouldBlock)).unwrap());
        let unsupported = std::io::Error::from(std::io::ErrorKind::Unsupported);
        assert!(lock_acquired(Err(fs::TryLockError::Error(unsupported))).is_err());
    }

    #[test]
    fn parent_lock_times_out_only_on_contention() {
        let (_dir, parent) = private_parent();
        let held = InstanceClaim::claim(&parent, None, Duration::from_secs(1)).unwrap();
        let Err(error) = InstanceClaim::claim(&parent, None, Duration::from_millis(100)) else {
            panic!("second claim must wait for the held parent lock");
        };
        assert!(error.to_string().contains("timed out"), "{error:#}");
        drop(held);
    }

    #[test]
    fn unreadable_owner_lock_keeps_the_instance() {
        let (_dir, parent) = private_parent();
        let stale = InstanceClaim::claim(&parent, None, Duration::from_secs(1)).unwrap();
        let stale_root = stale.root().to_owned();
        drop(stale);
        // A directory where the lock file should be makes opening it fail with something
        // other than NotFound, so the owner can't be judged.
        fs::create_dir(stale_root.join(OWNER_LOCK)).unwrap();
        let next = InstanceClaim::claim(&parent, None, Duration::from_secs(1)).unwrap();
        let _owner = own(next.root());
        assert_eq!(next.finish().unwrap(), 0);
        assert!(stale_root.is_dir());
    }

    #[test]
    fn make_writable_clears_read_only_files_below_a_tree() {
        let (dir, _) = private_parent();
        let tree = dir.path().join("i-dead");
        fs::create_dir_all(tree.join("objects/pack")).unwrap();
        let pack = tree.join("objects/pack/pack-1.pack");
        fs::write(&pack, "x").unwrap();
        let mut permissions = fs::metadata(&pack).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&pack, permissions).unwrap();
        make_writable(&tree).unwrap();
        assert!(!fs::metadata(&pack).unwrap().permissions().readonly());
        remove_tree(&tree).unwrap();
        assert!(!tree.exists());
    }

    #[test]
    fn symlinked_instance_names_are_not_followed() {
        let (dir, parent) = private_parent();
        let target = dir.path().join("target");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("keep"), "x").unwrap();
        let claim = InstanceClaim::claim(&parent, None, Duration::from_secs(1)).unwrap();
        std::os::unix::fs::symlink(&target, parent.join("i-0123456789abcdef")).unwrap();
        let _owner = own(claim.root());
        assert_eq!(claim.finish().unwrap(), 0);
        assert!(target.join("keep").is_file());
    }
}
