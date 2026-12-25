// SPDX-License-Identifier: MIT OR Apache-2.0

//! The format of a record file and its name.
//!
//! A record is one line of JSON, `{"revision":N,"written_at":"<RFC 3339>"}`, then the value's
//! bytes as they are.

use super::existing;
use bytes::Bytes;
use chrono::{DateTime, SecondsFormat, TimeDelta, Utc};
use serde::Deserialize;
use std::{
    fs::File,
    io::{self, ErrorKind, Read},
    path::Path,
};

/// The longest header line, its newline included. More than any real one needs.
pub(super) const HEADER_BYTES: usize = 128;

pub(super) struct Record {
    pub revision: u64,
    pub written_at: DateTime<Utc>,
    pub value: Bytes,
}

/// A record's header line.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Stamp {
    pub revision: u64,
    pub written_at: DateTime<Utc>,
}

pub(super) fn encode(record: &Record) -> Vec<u8> {
    let written_at = record
        .written_at
        .to_rfc3339_opts(SecondsFormat::AutoSi, true);
    let mut bytes = format!(
        "{{\"revision\":{},\"written_at\":\"{written_at}\"}}\n",
        record.revision
    )
    .into_bytes();
    bytes.extend_from_slice(&record.value);
    bytes
}

/// The record in a file's bytes, or `None` if they are anything else.
pub(super) fn decode(bytes: &[u8]) -> Option<Record> {
    let (header, value) = split(bytes)?;
    Some(Record {
        revision: header.revision,
        written_at: header.written_at,
        value: Bytes::copy_from_slice(value),
    })
}

/// The header of the record that starts with `start`, its first [`HEADER_BYTES`] bytes or more.
pub(super) fn decode_stamp(start: &[u8]) -> Option<Stamp> {
    split(start).map(|(header, _)| header)
}

fn split(bytes: &[u8]) -> Option<(Stamp, &[u8])> {
    let end = bytes.iter().take(HEADER_BYTES).position(|b| *b == b'\n')?;
    let header: Stamp = serde_json::from_slice(&bytes[..end]).ok()?;
    (header.revision > 0).then_some((header, &bytes[end + 1..]))
}

/// Whether a record written at `written_at` has outlived `retention`.
pub(super) fn expired(written_at: DateTime<Utc>, retention: TimeDelta) -> bool {
    written_at
        .checked_add_signed(retention)
        .is_some_and(|expires| expires <= Utc::now())
}

/// The stamp of the record at `path`, or `None` if there is no file.
pub(super) fn read_stamp(path: &Path) -> io::Result<Option<Stamp>> {
    match read_start(path)? {
        Some(start) => decode_stamp(&start)
            .map(Some)
            .ok_or_else(|| unreadable(path)),
        None => Ok(None),
    }
}

/// The error for a file that isn't a record. It names the file, so that an operator can find it,
/// but not its directory, which must stay out of the log.
pub(super) fn unreadable(path: &Path) -> io::Error {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    io::Error::new(ErrorKind::InvalidData, format!("unreadable record {name}"))
}

/// Enough of the file at `path` to decode its stamp, or `None` if there is no file.
pub(super) fn read_start(path: &Path) -> io::Result<Option<Vec<u8>>> {
    read_at_most(path, HEADER_BYTES)
}

/// The first `limit` bytes of the file at `path`, or `None` if there is no file.
pub(super) fn read_at_most(path: &Path, limit: usize) -> io::Result<Option<Vec<u8>>> {
    let Some(file) = existing(File::open(path))? else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    file.take(limit as u64).read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

/// The file that holds `key`. Uppercase letters are escaped so that keys differing only in case
/// stay apart on a case-insensitive filesystem, and the `k-` prefix keeps a key such as `con`
/// from naming a Windows device.
pub(super) fn file_name(key: &str) -> String {
    let mut name = String::from("k-");
    for c in key.chars() {
        match c {
            'A'..='Z' => name.extend(['+', c.to_ascii_lowercase()]),
            '/' => name.push_str("++"),
            _ => name.push(c),
        }
    }
    name.push_str(".rec");
    name
}

/// The key whose record `file_name` holds, or `None` if it isn't the name of a record file.
pub(super) fn key_of(file_name: &str) -> Option<String> {
    let encoded = file_name.strip_prefix("k-")?.strip_suffix(".rec")?;
    let mut key = String::with_capacity(encoded.len());
    let mut chars = encoded.chars();
    while let Some(c) = chars.next() {
        key.push(match c {
            '+' => match chars.next()? {
                '+' => '/',
                c @ 'a'..='z' => c.to_ascii_uppercase(),
                _ => return None,
            },
            'a'..='z' | '0'..='9' | '-' | '_' | '=' | '.' => c,
            _ => return None,
        });
    }
    (!key.is_empty()).then_some(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(time: &str) -> DateTime<Utc> {
        time.parse().unwrap()
    }

    #[test]
    fn record_round_trips_arbitrary_bytes() {
        let record = Record {
            revision: 7,
            written_at: at("2026-12-24T10:00:00Z"),
            value: Bytes::from_static(b"\xff\n{\"a\":1}\n"),
        };
        let decoded = decode(&encode(&record)).unwrap();
        assert_eq!(
            (decoded.revision, decoded.written_at, decoded.value),
            (7, record.written_at, record.value)
        );
    }

    #[test]
    fn decode_refuses_anything_that_is_not_a_record() {
        for bad in [
            &b""[..],
            b"{}",
            b"{\"revision\":0,\"written_at\":\"2026-12-24T10:00:00Z\"}\nx",
            b"not json\nvalue",
            b"{\"revision\":3}\nvalue",
        ] {
            assert!(decode(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn decode_refuses_an_overlong_header() {
        let header =
            "{\"revision\":18446744073709551615,\"written_at\":\"2026-12-24T10:00:00.123456789Z\"}";
        let padded = |length: usize| format!("{header:<length$}\nx").into_bytes();
        assert!(decode(&padded(HEADER_BYTES - 1)).is_some());
        assert!(decode(&padded(HEADER_BYTES)).is_none());
    }

    #[test]
    fn file_names_are_unique_whatever_the_filesystem_folds() {
        assert_eq!(file_name("r.42.pushed.abc"), "k-r.42.pushed.abc.rec");
        assert_eq!(file_name("a.B/c"), "k-a.+b++c.rec");
        assert_ne!(
            file_name("ab").to_lowercase(),
            file_name("aB").to_lowercase()
        );
        for key in ["k", "a.b", "r.1.s.a", "v.p.X_y-z=1", "CON", "a/b/C"] {
            assert_eq!(key_of(&file_name(key)).as_deref(), Some(key));
        }
        for other in [
            ".lock",
            ".revision",
            "t-0123456789abcdef.tmp",
            "k-a.rec.bak",
            "k-a+.rec",
            "k-A.rec",
            "k-.rec",
        ] {
            assert_eq!(key_of(other), None, "{other}");
        }
    }
}
