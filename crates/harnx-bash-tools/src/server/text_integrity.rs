//! Integrity of LF-delimited rows in a fully captured stream, before lossy display decoding.
#[derive(Default)]
pub(crate) struct Utf8Integrity {
    rows: usize,
    invalid: Vec<usize>,
}

impl Utf8Integrity {
    pub fn inspect(bytes: &[u8]) -> Self {
        if std::str::from_utf8(bytes).is_ok() {
            return Self::default();
        }
        let mut result = Self::default();
        for (index, row) in byte_rows(bytes).enumerate() {
            result.rows += 1;
            if std::str::from_utf8(row).is_err() {
                result.invalid.push(index);
            }
        }
        result
    }

    pub fn source_is_valid(&self) -> bool {
        self.invalid.is_empty()
    }

    pub fn window_is_valid(&self, head: Option<usize>, tail: Option<usize>) -> bool {
        if head.is_none() && tail.is_none() {
            return self.invalid.is_empty();
        }
        let head = head.unwrap_or(0).min(self.rows);
        let tail_start = self.rows.saturating_sub(tail.unwrap_or(0)).max(head);
        !self
            .invalid
            .iter()
            .any(|&row| row < head || row >= tail_start)
    }
}

/// Like `str::split_inclusive('\n')`, including its empty-source behavior.
pub(super) fn byte_rows(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes
        .split_inclusive(|&byte| byte == b'\n')
        .filter(|row| !row.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selected_integrity_proof_matches_raw_window_utf8_at_multibyte_boundaries() {
        for bytes in [
            b"".as_slice(),
            b"\xff",
            b"valid\n\xff\n",
            b"\xc3\n\xa9",
            b"ok\n\xe2\x82\nend",
            "α\r\n".as_bytes(),
            "α\r\nω".as_bytes(),
            b"\xff\n\xef\xbf\xbd",
        ] {
            let integrity = Utf8Integrity::inspect(bytes);
            for head in [None, Some(0), Some(1), Some(2), Some(usize::MAX)] {
                for tail in [None, Some(0), Some(1), Some(2), Some(usize::MAX)] {
                    let rows: Vec<_> = byte_rows(bytes).collect();
                    let selected: Vec<u8> = if head.is_none() && tail.is_none() {
                        bytes.to_vec()
                    } else {
                        let head = head.unwrap_or(0).min(rows.len());
                        let start = rows.len().saturating_sub(tail.unwrap_or(0)).max(head);
                        rows[..head]
                            .iter()
                            .chain(&rows[start..])
                            .copied()
                            .flatten()
                            .copied()
                            .collect()
                    };
                    assert_eq!(
                        integrity.window_is_valid(head, tail),
                        std::str::from_utf8(&selected).is_ok(),
                        "bytes={bytes:?}, head={head:?}, tail={tail:?}"
                    );
                }
            }
        }
    }
}
