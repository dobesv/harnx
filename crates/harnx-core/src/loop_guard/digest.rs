//! Order-insensitive hashing of JSON values.

use crate::partial_result::PARTIAL_RESULT_KEY;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::borrow::Cow;

pub(crate) type Fingerprint = [u8; 32];

/// Hash a JSON value so objects compare regardless of key order. The
/// workspace builds serde_json with `preserve_order`, and models emit the same
/// arguments with their keys in a different order from call to call.
pub(crate) fn fingerprint(value: &Value) -> Fingerprint {
    fingerprint_sized(value).0
}

/// The fingerprint the call guard compares a call's result by.
pub(crate) fn call_result_fingerprint(output: &Value) -> Fingerprint {
    fingerprint(&comparable(output))
}

/// `output` as the call guard compares it: a failure without the partial
/// result its tool recorded. That value names what this one attempt started,
/// such as a child session or a remote job, so it is new every time even when
/// the call keeps failing the same way.
///
/// A failed script's partial result, recognised by its `exit_code`, stays. It
/// holds the script's own output, while the error may give only the exit code,
/// so without it a test run whose failures change would look like a repeat.
fn comparable(output: &Value) -> Cow<'_, Value> {
    let failed = output.get("is_error").and_then(Value::as_bool) == Some(true);
    let recorded = output
        .get(PARTIAL_RESULT_KEY)
        .is_some_and(|partial| partial.get("exit_code").is_none());
    if !(failed && recorded) {
        return Cow::Borrowed(output);
    }
    let mut output = output.clone();
    if let Some(map) = output.as_object_mut() {
        map.shift_remove(PARTIAL_RESULT_KEY);
    }
    Cow::Owned(output)
}

/// A hasher that also counts what it is fed.
#[derive(Default)]
struct SizedHasher {
    hasher: Sha256,
    bytes: usize,
}

impl std::io::Write for SizedHasher {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.hasher.update(bytes);
        self.bytes += bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// [`fingerprint`] plus the size of the canonical JSON it hashed, which is
/// how large the value is wherever its key order lands. The JSON is hashed
/// as it is written, so a large result is never held a second time.
pub(crate) fn fingerprint_sized(value: &Value) -> (Fingerprint, usize) {
    let mut sized = SizedHasher::default();
    // A JSON value always serializes and this writer never fails, so there
    // is no error to act on.
    serde_json::to_writer(&mut sized, &sorted(value)).ok();
    (sized.hasher.finalize().into(), sized.bytes)
}

/// [`fingerprint_sized`] in a separate hash domain: the domain tag is hashed
/// first, so a value fingerprinted here never matches the same value
/// fingerprinted by [`fingerprint_sized`] or under another domain. The size
/// counts only the value.
pub(crate) fn fingerprint_sized_in(domain: &str, value: &Value) -> (Fingerprint, usize) {
    let mut sized = SizedHasher::default();
    sized.hasher.update(domain.as_bytes());
    // A NUL can't appear in a domain tag or open canonical JSON, so the tag
    // and the value can't run together.
    sized.hasher.update([0]);
    serde_json::to_writer(&mut sized, &sorted(value)).ok();
    (sized.hasher.finalize().into(), sized.bytes)
}

/// A tool call's identity: its name and its arguments, whatever their key
/// order.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) struct CallKey {
    name: String,
    arguments: Fingerprint,
}

impl CallKey {
    pub(crate) fn of(call: &crate::tool::ToolCall) -> Self {
        Self {
            name: call.name.clone(),
            arguments: fingerprint(&call.arguments),
        }
    }
}

pub(crate) fn to_hex(fingerprint: &Fingerprint) -> String {
    fingerprint
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

const HEX_RADIX: u32 = 16;
const HEX_DIGITS_PER_BYTE: usize = 2;

pub(crate) fn from_hex(hex: &str) -> Option<Fingerprint> {
    let mut out = Fingerprint::default();
    if hex.len() != out.len() * HEX_DIGITS_PER_BYTE || !hex.is_ascii() {
        return None;
    }
    for (byte, pair) in out
        .iter_mut()
        .zip(hex.as_bytes().chunks(HEX_DIGITS_PER_BYTE))
    {
        *byte = u8::from_str_radix(std::str::from_utf8(pair).ok()?, HEX_RADIX).ok()?;
    }
    Some(out)
}

fn sorted(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = Map::with_capacity(map.len());
            for key in keys {
                out.insert(key.clone(), sorted(&map[key]));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn key_order_does_not_change_the_fingerprint() {
        // Gemini sent these three keys in all six orders across one loop.
        let orders = [
            r#"{"limit":70,"offset":70,"path":"a.rs"}"#,
            r#"{"limit":70,"path":"a.rs","offset":70}"#,
            r#"{"offset":70,"limit":70,"path":"a.rs"}"#,
            r#"{"offset":70,"path":"a.rs","limit":70}"#,
            r#"{"path":"a.rs","limit":70,"offset":70}"#,
            r#"{"path":"a.rs","offset":70,"limit":70}"#,
        ];
        let first = fingerprint(&serde_json::from_str(orders[0]).unwrap());
        for order in orders {
            assert_eq!(
                fingerprint(&serde_json::from_str(order).unwrap()),
                first,
                "{order}"
            );
        }
    }

    #[test]
    fn nested_objects_are_order_insensitive_too() {
        let a = json!({"outer": {"b": 1, "a": [{"y": 2, "x": 1}]}});
        let b: Value = serde_json::from_str(r#"{"outer":{"a":[{"x":1,"y":2}],"b":1}}"#).unwrap();
        assert_eq!(fingerprint(&a), fingerprint(&b));
    }

    #[test]
    fn hex_round_trips_and_rejects_other_text() {
        let print = fingerprint(&json!({"a": 1}));
        assert_eq!(from_hex(&to_hex(&print)), Some(print));
        assert_eq!(from_hex("abc"), None);
        assert_eq!(from_hex(&"zz".repeat(32)), None);
    }

    #[test]
    fn the_size_is_that_of_the_canonical_json() {
        assert_eq!(fingerprint_sized(&json!({"b": 1, "a": "xy"})).1, 16);
    }

    #[test]
    fn different_values_differ() {
        assert_ne!(
            fingerprint(&json!({"offset": 70})),
            fingerprint(&json!({"offset": 71}))
        );
        assert_ne!(fingerprint(&json!([1, 2])), fingerprint(&json!([2, 1])));
    }
}
