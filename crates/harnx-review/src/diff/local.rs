// SPDX-License-Identifier: MIT OR Apache-2.0

use super::Blob;
use crate::policy;
use crate::{
    error::{Error, Result},
    model::validate_path,
};
use std::path::Path;

pub(super) async fn safe_parents(root: &Path, relative: &str) -> Result<bool> {
    validate_path(relative)?;
    let mut path = root.to_path_buf();
    let parts: Vec<_> = relative.split('/').collect();
    for part in &parts[..parts.len() - 1] {
        path.push(part);
        match tokio::fs::symlink_metadata(&path).await {
            Ok(m) if m.file_type().is_symlink() => {
                return Err(Error::invalid("local path crosses symlink"))
            }
            Ok(m) if !m.is_dir() => return Ok(false),
            Ok(_) => (),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(_) => return Err(Error::internal()),
        }
    }
    Ok(true)
}

async fn open_local(root: &Path, path: &str, cap: usize) -> Result<tokio::fs::File> {
    if !safe_parents(root, path).await? {
        return Err(Error::stale());
    }
    let full = root.join(path);
    let metadata = tokio::fs::symlink_metadata(&full)
        .await
        .map_err(|_| Error::stale())?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(Error::invalid("local symlink/directory reads forbidden"));
    }
    if metadata.len() > cap as u64 {
        return Err(Error::limit("local file read limit exceeded"));
    }
    // Capability-relative open prevents parent/final symlink swaps from escaping the configured checkout.
    // Nonblocking open also prevents a file swapped for a FIFO from pinning an I/O worker.
    let root = root.to_path_buf();
    let path = path.to_owned();
    let file = tokio::task::spawn_blocking(move || -> Result<std::fs::File> {
        let directory = cap_std::fs::Dir::open_ambient_dir(root, cap_std::ambient_authority())
            .map_err(|_| Error::stale())?;
        let mut options = cap_std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use cap_std::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        #[cfg(windows)]
        {
            use cap_std::fs::OpenOptionsExt;
            options.custom_flags(policy::OPEN_REPARSE_POINT);
        }
        let file = directory
            .open_with(path, &options)
            .map_err(|_| Error::stale())?;
        let metadata = file.metadata().map_err(|_| Error::stale())?;
        if !metadata.is_file() {
            return Err(Error::invalid("local special-file reads forbidden"));
        }
        if metadata.len() > cap as u64 {
            return Err(Error::limit("local file read limit exceeded"));
        }
        Ok(file.into_std())
    })
    .await
    .map_err(|_| Error::internal())??;
    Ok(tokio::fs::File::from_std(file))
}

pub(super) async fn read_local(root: &Path, path: &str, cap: usize) -> Result<Vec<u8>> {
    let file = open_local(root, path, cap).await?;
    use tokio::io::AsyncReadExt;
    let mut bytes = Vec::new();
    file.take(cap as u64 + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| Error::stale())?;
    if bytes.len() > cap {
        return Err(Error::limit("local file read limit exceeded"));
    }
    Ok(bytes)
}

/// Streaming fingerprint keeps large placeholders out of render/cache memory.
pub(super) async fn scan_local(root: &Path, path: &str, mode: String, cap: usize) -> Result<Blob> {
    use sha1::{Digest, Sha1};
    use tokio::io::AsyncReadExt;
    let mut file = open_local(root, path, cap).await?;
    let expected = file.metadata().await.map_err(|_| Error::stale())?.len();
    let mut hash = Sha1::new();
    hash.update(format!("blob {expected}\0"));
    let mut size = 0u64;
    let mut binary = false;
    let mut utf8 = Vec::with_capacity(policy::IO_BUFFER_BYTES + policy::UTF8_MAX_CHARACTER_BYTES);
    let mut buffer = [0u8; policy::IO_BUFFER_BYTES];
    loop {
        let n = file.read(&mut buffer).await.map_err(|_| Error::stale())?;
        if n == 0 {
            break;
        }
        size += n as u64;
        if size > cap as u64 {
            return Err(Error::limit("WORKTREE scan byte limit exceeded"));
        }
        hash.update(&buffer[..n]);
        binary |= buffer[..n].contains(&0);
        if !binary {
            utf8.extend_from_slice(&buffer[..n]);
            match std::str::from_utf8(&utf8) {
                Ok(_) => utf8.clear(),
                Err(error) if error.error_len().is_some() => {
                    binary = true;
                    utf8.clear();
                }
                Err(error) => {
                    let prefix = error.valid_up_to();
                    utf8.drain(..prefix);
                }
            }
        }
    }
    if size != expected {
        return Err(Error::stale());
    }
    binary |= !utf8.is_empty();
    Ok(Blob {
        id: format!("worktree:{}", hex(&hash.finalize())),
        mode,
        size,
        binary,
    })
}

pub(super) fn blob_id(bytes: &[u8]) -> String {
    use sha1::{Digest, Sha1};
    let mut hash = Sha1::new();
    hash.update(format!("blob {}\0", bytes.len()));
    hash.update(bytes);
    hex(&hash.finalize())
}
pub(super) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(text, "{byte:02x}");
    }
    text
}
