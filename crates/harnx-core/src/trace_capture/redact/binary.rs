//! Replacing inline binary data in tool values with `[omitted N bytes]`.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value};

use super::super::data_uri::contains_data_scheme;
use super::super::omitted_placeholder;
use super::embedded::{parse_embedded, Embedded};
use super::uri_payloads::redact_data_uris;

/// The `data:` URI scheme, matched in any case.
const DATA_SCHEME: &str = "data:";

/// Field names whose string value is always inline binary data.
const BINARY_FIELDS: [&str; 2] = ["blob", "base64"];

/// Fields holding the payload of an object that declares `encoding: base64`.
const ENCODED_FIELDS: [&str; 2] = ["content", "data"];

/// The MIME type (if given) and payload of a `data:` URI. The scheme matches
/// in any case, as RFC 2397 URIs do.
pub fn split_data_uri(url: &str) -> Option<(Option<&str>, &str)> {
    let scheme = url.get(..DATA_SCHEME.len())?;
    if !scheme.eq_ignore_ascii_case(DATA_SCHEME) {
        return None;
    }
    let (meta, payload) = url[DATA_SCHEME.len()..].split_once(',')?;
    let mime_type = meta.split(';').next().filter(|mime| !mime.is_empty());
    Some((mime_type, payload))
}

/// What [`walk_data_uris`] does to the parts of a JSON value that can carry
/// `data:` URIs or inline binary data. The trace redactor and the
/// compaction summarizer share the walk and differ only in these rules.
pub trait DataUriRules {
    /// `text` with its `data:` URIs replaced. Applied to every object key and
    /// to every string that holds no JSON object or array.
    fn text<'a>(&self, text: &'a str) -> Cow<'a, str>;

    /// Replace whole the fields of `map` that hold inline binary data, and
    /// say whether any changed. Runs after `map`'s keys are rewritten and
    /// before its values are walked.
    fn fields(&self, map: &mut Map<String, Value>) -> bool;

    /// The stand-in for `text`, a string holding JSON that repeats an object
    /// key. `parsed` keeps one value per key and hasn't been walked; the
    /// value it dropped can't be checked, so `text` must not be kept as is.
    fn ambiguous(&self, text: &str, parsed: Value) -> String;
}

/// Apply `rules` at every depth of `value`: to each key, to each object's
/// binary fields, and to each string. A string holding a JSON object or
/// array is parsed and walked the same way, then serialized again if that
/// changed anything; it is kept as written otherwise. Its serialized text is
/// never given to [`DataUriRules::text`], so JSON quoting can't sit between
/// a URI's scheme and its comma. Every nested string is parsed this way,
/// whether or not it contains `data:`, so a binary field inside it (`blob`)
/// is replaced just as in a root string. Keys are rewritten only when one
/// contains `data:` (in any case). Returns whether anything in `value`
/// changed.
pub fn walk_data_uris(value: &mut Value, rules: &dyn DataUriRules) -> bool {
    match value {
        Value::String(text) => walk_data_uri_string(text, rules),
        Value::Array(items) => items
            .iter_mut()
            .fold(false, |changed, item| walk_data_uris(item, rules) | changed),
        Value::Object(map) => {
            let keys = rewrite_keys(map, rules);
            let fields = rules.fields(map);
            map.values_mut().fold(keys | fields, |changed, item| {
                walk_data_uris(item, rules) | changed
            })
        }
        _ => false,
    }
}

/// [`walk_data_uris`] for one string; returns whether it changed.
pub fn walk_data_uri_string(text: &mut String, rules: &dyn DataUriRules) -> bool {
    let Cow::Owned(rewritten) = walk_data_uri_text(text, rules) else {
        return false;
    };
    *text = rewritten;
    true
}

/// [`walk_data_uris`] for borrowed text, allocating only when it changes.
/// Text that holds no JSON object or array, including JSON that fails to
/// parse, goes to [`DataUriRules::text`] whole.
pub fn walk_data_uri_text<'a>(text: &'a str, rules: &dyn DataUriRules) -> Cow<'a, str> {
    // `parse_embedded` only parses text that starts with `{` or `[`, and
    // `rules.text` returns at once when there is no `data:`, so plain text
    // costs one scan.
    match parse_embedded(text) {
        Some(Embedded::Json(mut parsed)) => {
            if walk_data_uris(&mut parsed, rules) {
                Cow::Owned(parsed.to_string())
            } else {
                Cow::Borrowed(text)
            }
        }
        Some(Embedded::Ambiguous(parsed)) => Cow::Owned(rules.ambiguous(text, parsed)),
        None => rules.text(text),
    }
}

/// Rewrite the keys of `map` with [`DataUriRules::text`]; returns whether
/// any changed. Two keys that differ only in a payload would rewrite to the
/// same key, so a rewritten key that is already taken, by a key left as is
/// or by an earlier rewrite, gets a ` #2`, ` #3`, ... suffix and every value
/// is kept.
fn rewrite_keys(map: &mut Map<String, Value>, rules: &dyn DataUriRules) -> bool {
    if !map.keys().any(|key| contains_data_scheme(key)) {
        return false;
    }
    let entries: Vec<(Option<String>, String, Value)> = std::mem::take(map)
        .into_iter()
        .map(|(key, value)| {
            let rewritten = match rules.text(&key) {
                Cow::Owned(rewritten) => Some(rewritten),
                Cow::Borrowed(_) => None,
            };
            (rewritten, key, value)
        })
        .collect();
    let mut taken: HashSet<String> = entries
        .iter()
        .filter(|(rewritten, _, _)| rewritten.is_none())
        .map(|(_, key, _)| key.clone())
        .collect();
    let mut suffixes = HashMap::new();
    let mut changed = false;
    for (rewritten, key, value) in entries {
        let key = match rewritten {
            Some(rewritten) => {
                changed = true;
                distinct_key(rewritten, &mut taken, &mut suffixes)
            }
            None => key,
        };
        map.insert(key, value);
    }
    changed
}

/// `key`, or `key` with the first ` #N` suffix not in `taken`; records the
/// result in `taken`. `suffixes` remembers the next `N` to try for each
/// `key`, so many keys rewritten alike don't retry the same suffixes.
fn distinct_key(
    key: String,
    taken: &mut HashSet<String>,
    suffixes: &mut HashMap<String, usize>,
) -> String {
    if taken.insert(key.clone()) {
        return key;
    }
    let next = suffixes.entry(key.clone()).or_insert(2);
    loop {
        let candidate = format!("{key} #{next}");
        *next += 1;
        if taken.insert(candidate.clone()) {
            return candidate;
        }
    }
}

/// The span rules: payloads and binary fields become `[omitted N bytes]`.
struct Placeholders;

impl DataUriRules for Placeholders {
    fn text<'a>(&self, text: &'a str) -> Cow<'a, str> {
        redact_data_uris(text)
    }

    fn fields(&self, map: &mut Map<String, Value>) -> bool {
        let mut changed = false;
        for field in binary_fields(map) {
            if let Some(Value::String(payload)) = map.get_mut(field) {
                *payload = omitted_placeholder(payload.len());
                changed = true;
            }
        }
        changed
    }

    fn ambiguous(&self, text: &str, _parsed: Value) -> String {
        omitted_placeholder(text.len())
    }
}

/// Replace inline binary data with placeholders, at any depth.
pub(super) fn replace_binary(value: &mut Value) {
    walk_data_uris(value, &Placeholders);
}

/// The fields of `map` that hold inline binary data.
fn binary_fields(map: &Map<String, Value>) -> Vec<&'static str> {
    let mut fields = BINARY_FIELDS.to_vec();
    let kind = map.get("type").and_then(Value::as_str);
    if matches!(kind, Some("image" | "audio")) {
        fields.push("data");
    }
    let encoding = map
        .get("encoding")
        .or_else(|| map.get("content_encoding"))
        .and_then(Value::as_str);
    if encoding.is_some_and(|encoding| encoding.eq_ignore_ascii_case("base64")) {
        fields.extend(ENCODED_FIELDS);
    }
    // An image that also declares `encoding: base64` names `data` twice; a
    // second pass would measure the placeholder instead of the payload.
    fields.sort_unstable();
    fields.dedup();
    fields
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A generated ` #N` key is reserved, so a later key that rewrites to
    /// the same text gets a suffix of its own.
    #[test]
    fn generated_keys_are_reserved() {
        let mut taken = HashSet::from(["k".to_owned()]);
        let mut suffixes = HashMap::new();
        assert_eq!(distinct_key("k".into(), &mut taken, &mut suffixes), "k #2");
        assert_eq!(
            distinct_key("k #2".into(), &mut taken, &mut suffixes),
            "k #2 #2"
        );
        assert_eq!(distinct_key("k".into(), &mut taken, &mut suffixes), "k #3");
        assert_eq!(taken.len(), 4);
    }

    /// Through the walk: the second key rewrites to the first generated
    /// key, and all three values survive.
    #[test]
    fn a_key_that_rewrites_to_a_generated_key_keeps_its_value() {
        let mut value = serde_json::json!({
            "data:,itemA": 1,
            "data:,itemB": 2,
            "data:,itemC #2": 3,
        });
        assert!(walk_data_uris(&mut value, &Placeholders));
        let map = value.as_object().unwrap();
        assert_eq!(map.len(), 3, "{value}");
        let mut values: Vec<_> = map.values().filter_map(Value::as_i64).collect();
        values.sort_unstable();
        assert_eq!(values, [1, 2, 3], "{value}");
    }
}
