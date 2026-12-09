//! Copies of a revision's tracked files in a scratch directory, for the
//! subcommands that compare a change with its base.
//!
//! The export goes through a throwaway index instead of `git worktree add`,
//! so it writes nothing under the repository's `.git`: agent sandboxes keep
//! `.git/worktrees` read-only.

use std::ffi::OsString;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use anyhow::{anyhow, Context, Result};
use tempfile::TempDir;

use crate::command_failure;

/// A new directory under the system temp dir, removed on drop. The name is
/// unique even across PID namespaces: sandboxed commands each see small PIDs
/// but share one temp dir.
pub fn scratch_dir(label: &str) -> Result<TempDir> {
    tempfile::Builder::new()
        .prefix(&format!("harnx-{label}-"))
        .tempdir()
        .with_context(|| format!("failed to create a scratch directory for {label}"))
}

/// Writes the files of `rev` that match `pathspecs` (every tracked file when
/// empty) under `dest`, through the throwaway index `index`. The repository's
/// own index and worktree list are left alone.
pub fn export_revision(
    root: &Path,
    rev: &str,
    dest: &Path,
    index: &Path,
    pathspecs: &[&str],
) -> Result<()> {
    // git runs in `root`, which would otherwise resolve relative paths.
    let dest = std::path::absolute(dest)
        .with_context(|| format!("failed to resolve {}", dest.display()))?;
    let index = std::path::absolute(index)
        .with_context(|| format!("failed to resolve {}", index.display()))?;
    let git_with_index = || {
        let mut command = Command::new("git");
        command.current_dir(root).env("GIT_INDEX_FILE", &index);
        command
    };
    let read_tree = git_with_index().args(["read-tree", rev]).output();
    check(read_tree, "git read-tree")?;

    let mut list = git_with_index()
        .args(["ls-files", "-z", "--"])
        .args(pathspecs)
        .stdout(Stdio::piped())
        .spawn()
        .context("failed to run git ls-files")?;
    let listed = list
        .stdout
        .take()
        .ok_or_else(|| anyhow!("git ls-files has no stdout"))?;
    let mut prefix = OsString::from("--prefix=");
    prefix.push(&dest);
    prefix.push("/");
    let checkout = git_with_index()
        .args(["checkout-index", "-z", "--stdin"])
        .arg(prefix)
        .stdin(listed)
        .output();
    let listing = list.wait().context("failed to wait for git ls-files")?;
    check(checkout, "git checkout-index")?;
    if !listing.success() {
        return Err(command_failure("git ls-files", listing, &[]));
    }
    Ok(())
}

fn check(output: std::io::Result<Output>, label: &str) -> Result<()> {
    let output = output.with_context(|| format!("failed to run {label}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(command_failure(label, output.status, &output.stderr))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn workspace_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
    }

    #[test]
    fn a_pathspec_limits_the_export_to_matching_files() {
        let scratch = scratch_dir("export-test").unwrap();
        let dest = scratch.path().join("tree");

        export_revision(
            &workspace_root(),
            "HEAD",
            &dest,
            &scratch.path().join("index"),
            &["*.rs"],
        )
        .unwrap();

        assert!(dest.join("xtask/src/main.rs").is_file());
        assert!(!dest.join("xtask/Cargo.toml").exists());
    }

    #[test]
    fn no_pathspec_exports_every_tracked_file() {
        let scratch = scratch_dir("export-test").unwrap();
        let dest = scratch.path().join("tree");

        export_revision(
            &workspace_root(),
            "HEAD",
            &dest,
            &scratch.path().join("index"),
            &[],
        )
        .unwrap();

        for file in [
            "Cargo.toml",
            "Cargo.lock",
            "xtask/Cargo.toml",
            "xtask/src/main.rs",
        ] {
            assert!(dest.join(file).is_file(), "{file} was not exported");
        }
    }

    #[test]
    fn scratch_dirs_with_the_same_label_are_distinct() {
        let first = scratch_dir("export-test").unwrap();
        let second = scratch_dir("export-test").unwrap();
        assert_ne!(first.path(), second.path());
    }
}
