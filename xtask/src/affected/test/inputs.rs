use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::process::Command;

use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};

use crate::affected::changed_paths;

pub(super) type Hash = [u8; 32];
// The base commit already identifies every unchanged file. Hash just the
// working-tree delta, including files Git hasn't seen yet and deletions.
pub(super) type Files = BTreeMap<String, Option<Hash>>;

pub(super) fn changed_since(before: &Files, after: &Files) -> Vec<String> {
    before
        .keys()
        .chain(after.keys())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter(|path| before.get(*path) != after.get(*path))
        .cloned()
        .collect()
}

pub(super) fn snapshot(root: &Path, base: &str) -> Result<Files> {
    changed_paths(root, base)?
        .into_iter()
        .map(|path| {
            let hash = fingerprint(&root.join(&path))
                .with_context(|| format!("cannot fingerprint {path}"))?;
            Ok((path, hash))
        })
        .collect()
}

// qual:allow(iosp) — kind, mode and finalize here are std and sha2 methods, not workspace calls.
fn fingerprint(path: &Path) -> Result<Option<Hash>> {
    let info = match path.symlink_metadata() {
        Ok(info) => info,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    let mut hash = Sha256::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        hash.update(info.permissions().mode().to_le_bytes());
    }
    if info.is_symlink() {
        hash.update(fs::read_link(path)?.as_os_str().as_encoded_bytes());
    } else if info.is_file() {
        hash.update(fs::read(path)?);
    } else if info.is_dir() {
        // A tracked file was replaced by a directory. Its children have
        // their own entries in the untracked list.
        return Ok(None);
    } else {
        bail!("unsupported file type");
    }
    Ok(Some(hash.finalize().into()))
}

pub(super) fn execution_context(root: &Path, base: &str) -> Result<Hash> {
    let mut hash = Sha256::new();
    hash.update(base);
    hash.update(root.as_os_str().as_encoded_bytes());
    hash.update(tool_version("rustc", &["-vV"])?);
    hash.update(tool_version("cargo", &["--version"])?);
    hash.update(tool_version("cargo", &["nextest", "--version"])?);
    hash_environment(&mut hash);
    Ok(hash.finalize().into())
}

fn tool_version(program: &str, args: &[&str]) -> Result<Vec<u8>> {
    let output = Command::new(program).args(args).output()?;
    if !output.status.success() {
        return Err(crate::command_failure(
            program,
            output.status,
            &output.stderr,
        ));
    }
    Ok(output.stdout)
}

fn hash_environment(hash: &mut Sha256) {
    for name in [
        "RUSTFLAGS",
        "CARGO_ENCODED_RUSTFLAGS",
        "CARGO_BUILD_TARGET",
        "RUSTUP_TOOLCHAIN",
        "HARNX_TEST_SANDBOX",
        "HARNX_IN_SANDBOX",
        "SANDBOX_RUNTIME",
        "NATS_SERVER_BIN",
        "CI",
        "NEXTEST_PROFILE",
        "NEXTEST_RETRIES",
        "INSTA_UPDATE",
    ] {
        if let Some(value) = std::env::var_os(name) {
            hash.update(name);
            hash.update(value.as_encoded_bytes());
            hash.update([0]);
        }
    }
}
