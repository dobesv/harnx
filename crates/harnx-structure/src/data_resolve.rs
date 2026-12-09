//! JSON Pointer selection below the outline. A data index stops at its entry
//! budget, so late members of large containers and values below the indexed
//! depth have no entry. For JSON syntax (JSON, NDJSON and the JSON segments of
//! mixed text) such a pointer resolves from its nearest indexed ancestor by
//! walking the already validated source bytes. YAML is not resolved here.
use crate::data_walk::{walk, AMBIGUOUS};
use crate::json_scan::{members, value_start};
use crate::size::human_size;
use crate::{compact, Entry, Format, Index};
use std::ops::Range;

/// An entry for `pointer` when no outline entry has that path. The entry's ID
/// is the pointer itself, so continuation hints select the same value again.
pub(crate) fn resolve(source: &str, index: &Index, pointer: &str) -> Result<Option<Entry>, String> {
    let walkable = matches!(index.format, Format::Json | Format::Ndjson | Format::Mixed);
    if !walkable || !index.complete || !pointer.starts_with('/') {
        return Ok(None);
    }
    let ancestor = nearest_ancestor(index, pointer)?;
    let Some((ancestor, rest)) = ancestor else {
        return Ok(None);
    };
    let tokens: Vec<String> = rest.split('/').skip(1).map(unescape).collect();
    let Some((span, kind)) = walk(source, index.format, ancestor, &tokens)? else {
        return Ok(None);
    };
    Ok(Some(entry(source, pointer, &tokens, span, kind)))
}

/// The deepest entry whose path is a proper prefix of `pointer`, with the
/// rest of the pointer.
fn nearest_ancestor<'a, 'p>(
    index: &'a Index,
    pointer: &'p str,
) -> Result<Option<(&'a Entry, &'p str)>, String> {
    for (end, _) in pointer.rmatch_indices('/') {
        let prefix = &pointer[..end];
        let mut found = index.entries.iter().filter(|e| e.qualified == prefix);
        if let Some(entry) = found.next() {
            if found.next().is_some() {
                return Err(AMBIGUOUS.into());
            }
            return Ok(Some((entry, &pointer[end..])));
        }
    }
    Ok(None)
}

fn unescape(token: &str) -> String {
    token.replace("~1", "/").replace("~0", "~")
}

/// An entry shaped like an indexed data row: containers show their member
/// count and size, scalars only their kind.
fn entry(
    source: &str,
    pointer: &str,
    tokens: &[String],
    span: Range<usize>,
    kind: &'static str,
) -> Entry {
    let name = compact(tokens.last().map_or("", String::as_str));
    let quoted = serde_json::to_string(&name).unwrap_or_default();
    let bytes = source.as_bytes();
    let count = || members(bytes, value_start(bytes, &span), span.end).len();
    let signature = match kind {
        "object" => format!("{quoted}: object{{{}}} {}", count(), human_size(span.len())),
        "array" => format!("{quoted}: array[{}] {}", count(), human_size(span.len())),
        "text" => format!("{quoted}: text {}", human_size(span.len())),
        _ => format!("{quoted}: {kind}"),
    };
    let line = |byte: usize| source[..byte].bytes().filter(|&b| b == b'\n').count() + 1;
    Entry {
        id: pointer.to_string(),
        name,
        qualified: pointer.to_string(),
        kind,
        signature,
        depth: pointer.matches('/').count() + 1,
        start_line: line(span.start),
        end_line: line(span.end.saturating_sub(1).max(span.start)),
        start_byte: span.start,
        end_byte: span.end,
    }
}
