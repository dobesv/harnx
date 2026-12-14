//! Independent input bound for complete-or-error retained streams.
use std::{io, path::Path};
use tokio::io::{AsyncRead, AsyncReadExt};

/// Not a delivery budget: narrow selections still need a completely captured, bounded source.
pub(super) const MAX_STRICT_SOURCE_BYTES: usize = 4 * 1024 * 1024;

pub(super) async fn read_strict(path: &Path) -> io::Result<String> {
    let bytes = read_bytes(path).await?;
    String::from_utf8(bytes).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

pub(super) async fn read_bytes(path: &Path) -> io::Result<Vec<u8>> {
    let file = tokio::fs::File::open(path).await?;
    read_bounded(file, MAX_STRICT_SOURCE_BYTES).await
}

/// Validate membership before display decoding. Grep requires every source row;
/// positional windows require only their selected rows. Read/capture loss is never waived.
pub(super) async fn read_command_source(
    path: &Path,
    head: Option<usize>,
    tail: Option<usize>,
    grep: bool,
) -> io::Result<String> {
    if grep {
        return read_strict(path).await;
    }
    let bytes = read_bytes(path).await?;
    let integrity = super::text_integrity::Utf8Integrity::inspect(&bytes);
    if !integrity.window_is_valid(head, tail) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "selected captured text contains invalid UTF-8; raw bytes remain in logs",
        ));
    }
    if integrity.source_is_valid() {
        return String::from_utf8(bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e));
    }
    // Only the proved-valid raw window reaches downstream display sanitization.
    // Reapplying the same positional window is idempotent, even if sanitization
    // erases an excluded unterminated row. No regex consumes lossy source text.
    Ok(harnx_structure::overflow::line_window(
        &String::from_utf8_lossy(&bytes),
        head,
        tail,
    ))
}

async fn read_bounded(reader: impl AsyncRead + Unpin, limit: usize) -> io::Result<Vec<u8>> {
    // Bound the read itself: a stat-only check races a running command's writes.
    let mut reader = reader.take((limit + 1) as u64);
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes).await?;
    if bytes.len() > limit {
        return Err(io::Error::other(format!(
            "strict retained-stream source exceeds {limit}-byte input ceiling; completeness cannot be certified. max_output_bytes does not raise this ceiling; use read_exec_log with on_overflow=head_tail and offset/limit, or process the retained log file externally"
        )));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests;
