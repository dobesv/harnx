//! Credential redaction over a serialized tool result: every string value,
//! and object keys inside the provider-controlled maps.

use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value};

/// Keys whose values are open maps the provider names freely. Everything
/// else in a `CallToolResult` (`content`, `annotations.audience`,
/// `isError`, ...) is protocol-defined, and renaming one of those keys would
/// change what the result means: a short `--header` value such as `ie`
/// would turn `audience` into `aud[redacted]nce`.
const OPEN_MAP_KEYS: [&str; 2] = ["structuredContent", "_meta"];

/// How many suffixed spellings a colliding redacted key may try before its
/// entry is dropped. Bounds the work an adversarial object can cause.
const MAX_SUFFIX_ATTEMPTS: u32 = 64;

/// Walk a serialized result and redact the in-use credential from every
/// string value, and from object keys under `structuredContent` and `_meta`
/// at any depth. A provider can echo the submitted token in content or use
/// it as a key in its own metadata; protocol keys are never renamed.
pub(crate) fn redact_value(value: &mut Value, auth: &dyn crate::UpstreamAuth) {
    let mut dropped = 0;
    redact_in(value, auth, false, &mut dropped);
    warn_dropped(dropped);
}

/// One warning per result, however many entries were dropped.
fn warn_dropped(dropped: usize) {
    if dropped > 0 {
        log::warn!(
            "dropped {dropped} tool result metadata entries whose redacted names stayed unsafe"
        );
    }
}

// qual:allow(iosp) reason: "recursive serde_json walk is match + recurse by nature; each arm is one line"
fn redact_in(value: &mut Value, auth: &dyn crate::UpstreamAuth, open: bool, dropped: &mut usize) {
    match value {
        Value::String(text) => {
            if let std::borrow::Cow::Owned(redacted) = auth.redact(text) {
                *text = redacted;
            }
        }
        Value::Array(items) => {
            for item in items {
                redact_in(item, auth, open, dropped);
            }
        }
        Value::Object(map) => {
            for (key, item) in map.iter_mut() {
                let open = open || OPEN_MAP_KEYS.contains(&key.as_str());
                redact_in(item, auth, open, dropped);
            }
            if open && map.keys().any(|key| has_secret(auth, key)) {
                *dropped += redact_keys(map, auth);
            }
        }
        _ => {}
    }
}

/// Redact the credential from an open map's keys, keeping entry order. Keys
/// that don't contain it keep their exact name. A redacted key that collides
/// with another key gets a `#N` suffix; see [`KeyAllocator`]. Returns how
/// many entries were dropped.
fn redact_keys(map: &mut Map<String, Value>, auth: &dyn crate::UpstreamAuth) -> usize {
    let entries = std::mem::take(map);
    let before = entries.len();
    let mut keys = KeyAllocator::new(&entries, auth);
    *map = entries
        .into_iter()
        .filter_map(|(key, item)| Some((keys.allocate(key)?, item)))
        .collect();
    before.saturating_sub(map.len())
}

pub(crate) fn has_secret(auth: &dyn crate::UpstreamAuth, text: &str) -> bool {
    matches!(auth.redact(text), std::borrow::Cow::Owned(_))
}

/// Picks the output name for each key of one open map.
///
/// Secret-free keys are reserved up front, so they never move. A redacted
/// key takes its plain redacted spelling when free; otherwise `spelling#2`,
/// `#3`, ... Every candidate is itself checked against the credential, since
/// `[redacted]` plus a suffix could spell a configured value, and a
/// per-spelling counter keeps the search linear across collisions. After
/// [`MAX_SUFFIX_ATTEMPTS`] rejected candidates the entry is dropped rather
/// than emitted under an unsafe name.
struct KeyAllocator<'a> {
    auth: &'a dyn crate::UpstreamAuth,
    taken: HashSet<String>,
    next_suffix: HashMap<String, u32>,
}

impl<'a> KeyAllocator<'a> {
    fn new(entries: &Map<String, Value>, auth: &'a dyn crate::UpstreamAuth) -> Self {
        let taken = entries
            .keys()
            .filter(|key| !has_secret(auth, key))
            .cloned()
            .collect();
        Self {
            auth,
            taken,
            next_suffix: HashMap::new(),
        }
    }

    /// The name to emit `key` under, or `None` to drop the entry.
    fn allocate(&mut self, key: String) -> Option<String> {
        let spelling = match self.auth.redact(&key) {
            std::borrow::Cow::Borrowed(_) => return Some(key),
            std::borrow::Cow::Owned(spelling) => spelling,
        };
        if self.usable(&spelling) {
            self.taken.insert(spelling.clone());
            return Some(spelling);
        }
        let first = self.next_suffix.get(&spelling).copied().unwrap_or(2);
        let found = (first..first + MAX_SUFFIX_ATTEMPTS)
            .map(|suffix| (suffix, format!("{spelling}#{suffix}")))
            .find(|(_, candidate)| self.usable(candidate));
        let next = found
            .as_ref()
            .map_or(first + MAX_SUFFIX_ATTEMPTS, |(suffix, _)| suffix + 1);
        self.next_suffix.insert(spelling, next);
        if let Some((_, candidate)) = found {
            self.taken.insert(candidate.clone());
            return Some(candidate);
        }
        None
    }

    fn usable(&self, candidate: &str) -> bool {
        !self.taken.contains(candidate) && !has_secret(self.auth, candidate)
    }
}

#[cfg(test)]
mod tests;
