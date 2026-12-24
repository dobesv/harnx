//! Shared resolution, row summaries, NDJSON and mixed segments.
use super::*;
use sha2::{Digest, Sha256};

fn index(format: Format, source: &str) -> Index {
    parse(format, source, snapshot(format, source)).unwrap()
}

fn selected<'a>(index: &Index, source: &'a str, path: &str) -> &'a str {
    let entries = index.matches(path).unwrap();
    assert_eq!(entries.len(), 1, "{path}: {entries:?}");
    &source[entries[0].start_byte..entries[0].end_byte]
}

#[test]
fn large_json_array_rows_show_length_and_size() {
    let items: Vec<String> = (0..1000).map(|i| format!("{{\"id\":{i}}}")).collect();
    let source = format!(
        "{{\"items\":[{}],\"meta\":{{\"a\":1,\"b\":2}}}}",
        items.join(",")
    );
    let idx = index(Format::Json, &source);
    assert!(idx.complete, "{:?}", idx.notes);
    let items = idx.matches("/items").unwrap()[0];
    let size = human_size(items.end_byte - items.start_byte);
    assert_eq!(items.signature, format!("\"items\": array[1000] {size}"));
    assert!(size.ends_with("KiB"), "{size}");
    assert_eq!(
        idx.matches("/meta").unwrap()[0].signature,
        "\"meta\": object{2} 20 B"
    );
    assert_eq!(
        idx.matches("/meta/a").unwrap()[0].signature,
        "\"a\": number"
    );
    assert!(idx.entries[0]
        .signature
        .starts_with("\"(root)\": object{2} "));
}

#[test]
fn wide_nested_data_is_depth_limited_but_selectable() {
    // 3000 records with 5 members each (18001 values) exceed the entry budget.
    let records: Vec<String> = (0..3000)
        .map(|i| format!("{{\"id\":{i},\"a\":1,\"b\":2,\"c\":3,\"d\":4}}"))
        .collect();
    let source = format!("[{}]", records.join(","));
    let idx = index(Format::Json, &source);
    assert!(idx.complete, "{:?}", idx.notes);
    // Every record is indexed; their members fill the rest in document order.
    assert_eq!(idx.entries.len(), MAX_ENTRIES);
    assert!(
        idx.notes
            .iter()
            .any(|n| n.contains("below the indexed depth")),
        "{:?}",
        idx.notes
    );
    assert_eq!(selected(&idx, &source, "/2999"), records[2999]);
    assert_eq!(selected(&idx, &source, "/0/d"), "\"d\":4");
    assert!(idx.matches("/2999/d").unwrap().is_empty());
}

#[test]
fn ndjson_records_are_addressable() {
    let source = "{\"level\":\"info\",\"n\":1}\n{\"level\":\"warn\",\"tags\":[1,2]}\n\n[3, 4e+2]\n";
    let idx = index(Format::Ndjson, source);
    assert!(idx.complete, "{:?}", idx.notes);
    assert_eq!(idx.entries[0].kind, "stream");
    assert!(idx.entries[0].signature.starts_with("NDJSON records[3] "));
    assert_eq!(
        selected(&idx, source, "/1"),
        "{\"level\":\"warn\",\"tags\":[1,2]}"
    );
    assert_eq!(selected(&idx, source, "/1/tags/1"), "2");
    assert_eq!(selected(&idx, source, "/2/1"), "4e+2");
    let bad = index(Format::Ndjson, "{\"a\":1}\n{'b':2}\n");
    assert!(!bad.complete);
    // Declared NDJSON accepts scalar records; detection only guesses NDJSON
    // when every record is an object or array, so number lists stay text.
    let scalars = "1\n\"two\"\nnull\n";
    let idx = index(Format::Ndjson, scalars);
    assert!(idx.complete, "{:?}", idx.notes);
    assert_eq!(selected(&idx, scalars, "/1"), "\"two\"");
    assert_ne!(detect(scalars), Some(Format::Ndjson));
}

#[test]
fn mixed_segments_keep_log_lines_as_text() {
    let source = "[INFO] x\n[INFO] starting run\n\nResult:\n{\"rows\": [1, 2, 3],\n \"ok\": true}\n[WARN] slow\n[{\"a\":1}][2]\n";
    assert_eq!(detect(source), Some(Format::Mixed));
    let idx = index(Format::Mixed, source);
    assert!(idx.complete, "{:?}", idx.notes);
    let segments: Vec<_> = idx
        .entries
        .iter()
        .filter(|e| e.depth == 2)
        .map(|e| (e.qualified.as_str(), e.kind))
        .collect();
    assert_eq!(
        segments,
        [
            ("/0", "text"),
            ("/1", "text"),
            ("/2", "object"),
            ("/3", "text"),
            ("/4", "array"),
            ("/5", "array"),
        ]
    );
    assert_eq!(
        selected(&idx, source, "/0"),
        "[INFO] x\n[INFO] starting run\n"
    );
    assert!(
        idx.entries[1].signature.contains("| [INFO] x"),
        "{}",
        idx.entries[1].signature
    );
    assert_eq!(
        selected(&idx, source, "/2"),
        "{\"rows\": [1, 2, 3],\n \"ok\": true}"
    );
    assert_eq!(selected(&idx, source, "/2/rows/2"), "3");
    assert_eq!(selected(&idx, source, "/4/0/a"), "\"a\":1");
    assert_eq!(selected(&idx, source, "/5"), "[2]");
    assert!(idx.matches("/2").unwrap()[0]
        .signature
        .starts_with("\"2\": object{2} "));
}

#[test]
fn resolver_precedence_and_conservative_detection() {
    let json = "{\"a\":1}";
    let hint = |language, mime| FormatHint {
        language,
        mime,
        path: None,
    };
    assert_eq!(
        resolve_format(&hint(None, None), json),
        Ok(Some(Format::Json))
    );
    assert_eq!(
        resolve_format(&hint(Some("yaml"), Some("application/json")), json),
        Ok(Some(Format::Yaml))
    );
    assert_eq!(
        resolve_format(
            &hint(None, Some("application/x-ndjson; charset=utf-8")),
            json
        ),
        Ok(Some(Format::Ndjson))
    );
    // Generic text falls through to detection.
    assert_eq!(
        resolve_format(&hint(None, Some("text/plain")), "note\n{\"a\":1}\n"),
        Ok(Some(Format::Mixed))
    );
    let path = FormatHint {
        path: Some(Path::new("log.jsonl")),
        ..Default::default()
    };
    assert_eq!(resolve_format(&path, ""), Ok(Some(Format::Ndjson)));
    assert!(resolve_format(&hint(Some("cobol"), None), json).is_err());
    for text in [
        "[INFO] x\n",
        "plain words\n",
        "42",
        "\"s\"",
        "[1, 2] tail\n",
    ] {
        assert_eq!(detect(text), None, "{text}");
    }
    assert_eq!(detect("{\"a\":1}\n{\"b\":2}\n"), Some(Format::Ndjson));
    assert_eq!(detect("{\"a\":1}{\"b\":2}"), Some(Format::Mixed));
    assert_eq!(detect(&"x".repeat(MAX_SOURCE_BYTES + 1)), None);
    for format in [Format::Json, Format::Yaml, Format::Ndjson, Format::Markdown] {
        assert_eq!(mime_format(format.mime_type()), Some(format));
    }
    assert_eq!(mime_format(Format::Mixed.mime_type()), None);
}

#[test]
fn ids_from_older_index_versions_or_content_are_stale() {
    let source = "{\"a\":[1,2]}";
    let idx = index(Format::Json, source);
    // The v2 ID a previous binary would have shown for these unchanged bytes.
    let mut digest = Sha256::new();
    digest.update("v2");
    digest.update("json");
    digest.update(source);
    let hex: String = digest
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let old = format!("v2-{}:2", &hex[..ID_HASH_HEX]);
    assert!(idx.matches(&old).unwrap_err().contains("Stale"));
    let changed = index(Format::Json, "{\"a\":[1,3]}");
    let id = &idx.entries[1].id;
    assert!(id.starts_with("v3-"));
    assert!(changed.matches(id).unwrap_err().contains("Stale"));
}

#[test]
fn mixed_index_past_its_deadline_is_partial() {
    let source = "log start\n{\"a\":1}\nmiddle\n{\"b\":2}\n";
    let mut idx = Index::new(Format::Mixed, snapshot(Format::Mixed, source), source);
    // An already-expired deadline: segmenting fails or the segment loop stops.
    let expired = std::time::Instant::now() - std::time::Duration::from_secs(1);
    mixed::extract_mixed(source, &mut idx, expired);
    assert!(!idx.complete, "{:?}", idx.notes);
    assert!(idx.notes.iter().any(|n| n.contains("time budget")));
}

/// Running out of time says nothing about the source, so the next read of the
/// same source has to parse it again.
#[test]
fn an_index_cut_short_by_the_time_budget_is_not_reused() {
    harnx_core::require_nextest();
    let source = "log start\n{\"a\":1}\nmiddle\n{\"b\":2}\n";
    let index = || crate::overflow::index_blocking(Format::Mixed, source).unwrap();

    crate::set_parse_budget_for_tests(std::time::Duration::ZERO);
    let cut_short = index();
    assert!(!cut_short.complete, "{:?}", cut_short.notes);

    crate::set_parse_budget_for_tests(std::time::Duration::from_secs(600));
    let complete = index();
    assert!(complete.complete, "{:?}", complete.notes);
    assert!(
        std::sync::Arc::ptr_eq(&complete, &index()),
        "a complete index is reused"
    );
}
