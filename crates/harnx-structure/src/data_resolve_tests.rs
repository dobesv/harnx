//! Selection of JSON Pointers past the entry budget.
use super::*;

fn index(format: Format, source: &str) -> Index {
    parse(format, source, snapshot(format, source)).unwrap()
}

/// Source text of `pointer`, from the outline or the resolver.
fn select<'a>(idx: &Index, source: &'a str, pointer: &str) -> Result<Option<&'a str>, String> {
    let entries = idx.matches(pointer)?;
    if let [entry] = entries.as_slice() {
        return Ok(Some(&source[entry.start_byte..entry.end_byte]));
    }
    assert!(entries.is_empty(), "{pointer}: {entries:?}");
    let entry = data_resolve::resolve(source, idx, pointer)?;
    Ok(entry.map(|e| &source[e.start_byte..e.end_byte]))
}

fn record(i: usize) -> String {
    format!(r#"{{"id": {i}, "name": "n{i}", "tags": [1, {i}], "on": true}}"#)
}

fn json_array(records: usize, special: &str) -> String {
    let mut items: Vec<_> = (0..records).map(record).collect();
    items[records - 2] = special.into();
    format!("[\n{}\n]", items.join(",\n"))
}

#[test]
fn json_records_past_the_entry_budget_resolve_to_exact_bytes() {
    let special = r#"{"a/b": {"c\"d": [0, "x]"]}, "k": 1, "k": 2, "e~f": null}"#;
    let source = json_array(12_000, special);
    let idx = index(Format::Json, &source);
    assert!(idx.complete, "{:?}", idx.notes);
    assert!(idx.entries.len() <= MAX_ENTRIES);
    assert!(idx.matches("/11000").unwrap().is_empty());
    let ok = |p| select(&idx, &source, p).unwrap().unwrap();
    assert_eq!(ok("/11000"), record(11000));
    assert_eq!(ok("/17"), record(17));
    assert_eq!(ok("/11000/name"), r#""name": "n11000""#);
    assert_eq!(ok("/17/tags/1"), "17");
    assert_eq!(ok("/11998/a~1b/c\"d/1"), r#""x]""#);
    assert_eq!(ok("/11998/e~0f"), r#""e~f": null"#);
    assert_eq!(ok("/11999/tags"), r#""tags": [1, 11999]"#);
    for missing in ["/12000", "/01", "/-", "/11000/nope", "/11000/id/0", "/x"] {
        assert_eq!(select(&idx, &source, missing).unwrap(), None, "{missing}");
    }
    let err = select(&idx, &source, "/11998/k").unwrap_err();
    assert!(err.contains("Ambiguous"), "{err}");

    let entry = data_resolve::resolve(&source, &idx, "/11000")
        .unwrap()
        .unwrap();
    assert_eq!(entry.id, "/11000");
    assert_eq!(entry.kind, "object");
    assert_eq!(entry.start_line, 11002);
    assert!(
        entry.signature.starts_with(r#""11000": object{4} "#),
        "{}",
        entry.signature
    );
    let tags = data_resolve::resolve(&source, &idx, "/11000/tags")
        .unwrap()
        .unwrap();
    assert!(
        tags.signature.starts_with(r#""tags": array[2] "#),
        "{}",
        tags.signature
    );
}

#[test]
fn ndjson_records_past_the_entry_budget_resolve() {
    let source: String = (0..12_000).map(|i| record(i) + "\n").collect();
    let idx = index(Format::Ndjson, &source);
    assert!(idx.complete, "{:?}", idx.notes);
    assert!(idx.entries[0]
        .signature
        .starts_with("NDJSON records[12000] "));
    let ok = |p| select(&idx, &source, p).unwrap().unwrap();
    assert_eq!(ok("/11500"), record(11500));
    assert_eq!(ok("/11999/id"), r#""id": 11999"#);
    assert_eq!(select(&idx, &source, "/12000").unwrap(), None);
}

/// 10,005 records, then `tail`.
fn ndjson_with_tail(tail: &str) -> String {
    let mut source: String = (0..10_005).map(|i| record(i) + "\n").collect();
    source.push_str(tail);
    source.push('\n');
    source
}

#[test]
fn ndjson_values_without_a_separator_are_rejected() {
    for tail in ["123{\"a\":1}", "true[1]", "null\"x\"", "123true"] {
        let source = ndjson_with_tail(tail);
        let mut idx = index(Format::Ndjson, &source);
        assert!(!idx.complete, "{tail}: {:?}", idx.notes);
        assert!(
            idx.notes.iter().any(|n| n.contains("not strict JSON")),
            "{tail}: {:?}",
            idx.notes
        );
        assert_eq!(select(&idx, &source, "/10005").unwrap(), None, "{tail}");
        // Even if validation let it through, the walker terminates and splits
        // values where the grammar does.
        idx.complete = true;
        let first = tail.find(['{', '[', '"']).unwrap_or(3);
        assert_eq!(
            select(&idx, &source, "/10005").unwrap(),
            Some(&tail[..first])
        );
        assert_eq!(
            select(&idx, &source, "/10006").unwrap(),
            Some(&tail[first..])
        );
        assert_eq!(select(&idx, &source, "/10007").unwrap(), None);
    }
}

#[test]
fn ndjson_values_separated_by_spaces_match_the_outline() {
    for (tail, first, second) in [
        ("123 {\"a\":1}", "123", "{\"a\":1}"),
        ("true [1]", "true", "[1]"),
        ("null \"x\"", "null", "\"x\""),
        ("123 true", "123", "true"),
    ] {
        let source = ndjson_with_tail(tail);
        let idx = index(Format::Ndjson, &source);
        assert!(idx.complete, "{tail}: {:?}", idx.notes);
        assert!(idx.entries[0]
            .signature
            .starts_with("NDJSON records[10007] "));
        assert_eq!(select(&idx, &source, "/10005").unwrap(), Some(first));
        assert_eq!(select(&idx, &source, "/10006").unwrap(), Some(second));
        assert_eq!(select(&idx, &source, "/10007").unwrap(), None);
        assert_eq!(
            select(&idx, &source, "/10004").unwrap(),
            Some(&*record(10_004))
        );
    }
}

#[test]
fn small_ndjson_without_a_separator_is_rejected() {
    let idx = index(Format::Ndjson, "1\n123true\n");
    assert!(!idx.complete, "{:?}", idx.notes);
}

#[test]
fn mixed_segments_past_the_entry_budget_resolve() {
    let mut source = String::new();
    for i in 0..3_000 {
        source.push_str(&format!("line {i}\n{}\n", record(i)));
    }
    let idx = index(Format::Mixed, &source);
    assert!(idx.complete, "{:?}", idx.notes);
    assert!(idx.matches("/5999").unwrap().is_empty());
    let ok = |p| select(&idx, &source, p).unwrap().unwrap();
    assert_eq!(ok("/5998"), "line 2999\n");
    assert_eq!(ok("/5999"), record(2999));
    assert_eq!(ok("/5999/name"), r#""name": "n2999""#);
    assert_eq!(select(&idx, &source, "/5998/x").unwrap(), None);
}

#[test]
fn yaml_is_not_resolved_past_the_outline() {
    let source = "a: 1\n";
    let idx = index(Format::Yaml, source);
    assert!(data_resolve::resolve(source, &idx, "/0/b")
        .unwrap()
        .is_none());
}
