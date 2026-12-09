//! Byte-level walking of JSON text that has already been validated as strict
//! JSON. Used to address values the outline did not index, without building a
//! tree for the whole container.
use std::ops::Range;

/// One member of an object or array: the key range (objects only, quotes
/// included) and the whole member (`"key": value` or the item).
pub(crate) struct Member {
    pub key: Option<Range<usize>>,
    pub span: Range<usize>,
}

pub(crate) fn skip_ws(bytes: &[u8], mut pos: usize, end: usize) -> usize {
    while pos < end && matches!(bytes[pos], b' ' | b'\t' | b'\r' | b'\n') {
        pos += 1;
    }
    pos
}

/// `pos` is at an opening quote; returns the byte after the closing quote.
fn string_end(bytes: &[u8], mut pos: usize, end: usize) -> usize {
    pos += 1;
    while pos < end {
        match bytes[pos] {
            b'\\' => pos += 2,
            b'"' => return pos + 1,
            _ => pos += 1,
        }
    }
    end
}

/// End of the value starting at `pos`. Always past `pos` when `pos < end`, so
/// callers looping over values make progress on any input, valid or not.
pub(crate) fn value_end(bytes: &[u8], pos: usize, end: usize) -> usize {
    if pos >= end {
        return pos;
    }
    let scan = |pos: usize, token: fn(&u8) -> bool| {
        pos + bytes[pos..end].iter().take_while(|b| token(b)).count()
    };
    let value_end = match bytes[pos] {
        b'"' => string_end(bytes, pos, end),
        b'{' | b'[' => container_end(bytes, pos, end),
        b'-' | b'0'..=b'9' => scan(pos, |b| {
            matches!(b, b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-')
        }),
        b'a'..=b'z' => scan(pos, u8::is_ascii_lowercase),
        // Not a value start: consume one byte so scanning still advances.
        _ => pos + 1,
    };
    value_end.clamp(pos + 1, end)
}

fn container_end(bytes: &[u8], mut pos: usize, end: usize) -> usize {
    let mut depth = 0usize;
    while pos < end {
        match bytes[pos] {
            b'"' => {
                pos = string_end(bytes, pos, end);
                continue;
            }
            b'{' | b'[' => depth += 1,
            b'}' | b']' => {
                depth -= 1;
                if depth == 0 {
                    return pos + 1;
                }
            }
            _ => {}
        }
        pos += 1;
    }
    end
}

/// Start of the value in `span`, which is either a value or an object member
/// (`"key": value`), as outline entries for object members are.
pub(crate) fn value_start(bytes: &[u8], span: &Range<usize>) -> usize {
    if bytes.get(span.start) != Some(&b'"') {
        return span.start;
    }
    let after = skip_ws(bytes, string_end(bytes, span.start, span.end), span.end);
    if bytes.get(after) == Some(&b':') && after < span.end {
        skip_ws(bytes, after + 1, span.end)
    } else {
        span.start
    }
}

/// Members of the object or array starting at `open`. Empty for scalars.
pub(crate) fn members(bytes: &[u8], open: usize, end: usize) -> Vec<Member> {
    let object = match bytes.get(open) {
        Some(b'{') => true,
        Some(b'[') => false,
        _ => return Vec::new(),
    };
    let mut found = Vec::new();
    let mut pos = skip_ws(bytes, open + 1, end);
    while pos < end && !matches!(bytes[pos], b'}' | b']') {
        let start = pos;
        let key = object.then(|| {
            let key_end = string_end(bytes, pos, end);
            pos = skip_ws(bytes, (skip_ws(bytes, key_end, end) + 1).min(end), end);
            start..key_end
        });
        let value_end = value_end(bytes, pos, end);
        found.push(Member {
            key,
            span: start..value_end,
        });
        pos = skip_ws(bytes, value_end, end);
        if bytes.get(pos) == Some(&b',') {
            pos = skip_ws(bytes, pos + 1, end);
        }
    }
    found
}

/// Top-level values of a whitespace-separated stream (NDJSON).
pub(crate) fn stream_values(bytes: &[u8], end: usize) -> Vec<Range<usize>> {
    let mut values = Vec::new();
    let mut pos = skip_ws(bytes, 0, end);
    while pos < end {
        let value_end = value_end(bytes, pos, end);
        values.push(pos..value_end);
        pos = skip_ws(bytes, value_end, end);
    }
    values
}

/// JSON kind of the value whose first byte is `first`.
pub(crate) fn value_kind(first: u8) -> &'static str {
    match first {
        b'{' => "object",
        b'[' => "array",
        b'"' => "string",
        b't' | b'f' => "boolean",
        b'n' => "null",
        _ => "number",
    }
}

/// Decoded text of an object key range (quotes included).
pub(crate) fn key_text(source: &str, key: &Range<usize>) -> Option<String> {
    let raw = &source[key.clone()];
    if !raw.contains('\\') {
        return raw.get(1..raw.len() - 1).map(str::to_owned);
    }
    serde_json::from_str(raw).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn members_cover_pairs_items_strings_with_brackets_and_nesting() {
        let source = r#"{"a": [1, {"b": "]}"}], "c\"d" : null, "e":-1.5e+3}"#;
        let bytes = source.as_bytes();
        let found = members(bytes, 0, source.len());
        let spans: Vec<_> = found.iter().map(|m| &source[m.span.clone()]).collect();
        assert_eq!(
            spans,
            [
                r#""a": [1, {"b": "]}"}]"#,
                r#""c\"d" : null"#,
                r#""e":-1.5e+3"#
            ]
        );
        assert_eq!(
            key_text(source, found[1].key.as_ref().unwrap()).unwrap(),
            "c\"d"
        );
        let array = value_start(bytes, &found[0].span);
        assert_eq!(&source[array..found[0].span.end], r#"[1, {"b": "]}"}]"#);
        let items = members(bytes, array, source.len());
        let items: Vec<_> = items.iter().map(|m| &source[m.span.clone()]).collect();
        assert_eq!(items, ["1", r#"{"b": "]}"}"#]);
        let scalar = value_start(bytes, &found[2].span);
        assert_eq!(&source[scalar..found[2].span.end], "-1.5e+3");
        assert!(members(bytes, scalar, source.len()).is_empty());
    }

    #[test]
    fn stream_values_split_records() {
        let source = "{\"a\":1}\n [2]\r\n\n\"x\" 3\n";
        let values: Vec<_> = stream_values(source.as_bytes(), source.len())
            .into_iter()
            .map(|r| &source[r])
            .collect();
        assert_eq!(values, ["{\"a\":1}", "[2]", "\"x\"", "3"]);
    }

    fn split(source: &str) -> Vec<&str> {
        stream_values(source.as_bytes(), source.len())
            .into_iter()
            .map(|r| &source[r])
            .collect()
    }

    #[test]
    fn scalars_end_at_the_next_value_start() {
        // Validation rejects these unseparated records; the scanner must
        // still split them the way the grammar does and keep moving.
        assert_eq!(split("123{\"a\":1}"), ["123", "{\"a\":1}"]);
        assert_eq!(split("true[1]"), ["true", "[1]"]);
        assert_eq!(split("null\"x\""), ["null", "\"x\""]);
        assert_eq!(split("123true"), ["123", "true"]);
        assert_eq!(split("-1.5e+3,false"), ["-1.5e+3", ",", "false"]);
    }

    /// Every range is non-empty, in bounds and after the previous one, so
    /// the number of values never exceeds the number of bytes.
    fn assert_progress(source: &[u8]) {
        let mut last = 0;
        for range in stream_values(source, source.len()) {
            assert!(range.start >= last && range.start < range.end, "{range:?}");
            assert!(range.end <= source.len());
            last = range.end;
        }
        for open in 0..source.len() {
            let mut last = open;
            for member in members(source, open, source.len()) {
                let span = member.span;
                assert!(span.start >= last && span.start < span.end, "{span:?}");
                assert!(span.end <= source.len());
                last = span.end;
            }
        }
    }

    #[test]
    fn scanning_any_bytes_makes_progress() {
        for source in [
            "}",
            "]",
            ",",
            ":",
            "{",
            "[",
            "\"",
            "\\",
            "{\"a\"",
            "{\"a\":",
            "{\"a\" 1}",
            "[,,]",
            "{,}",
            "}}]],,::",
            "\"\\",
            "123}",
            "1\"",
            "{\"a\":1}}",
            "\u{e9}\u{1f600}",
        ] {
            assert_progress(source.as_bytes());
        }
    }

    #[test]
    fn scanning_mutated_json_terminates() {
        let base = br#"{"a": [1, {"b": "]}\"x"}], "c": -1.5e+3, "d": [true, false, null], "e": {}}
[1, 2] "s" 3 null
"#;
        // Deterministic xorshift so failures reproduce.
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let alphabet = b"{}[]\",:\\ \n0-eE.+truefalsnx";
        for _ in 0..2_000 {
            let mut source = base.to_vec();
            for _ in 0..1 + next() % 6 {
                let at = (next() as usize) % source.len();
                let byte = alphabet[(next() as usize) % alphabet.len()];
                match next() % 3 {
                    0 => source[at] = byte,
                    1 => source.insert(at, byte),
                    _ => {
                        source.remove(at);
                    }
                }
            }
            assert_progress(&source);
        }
    }
}
