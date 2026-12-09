use super::*;

fn index(format: Format, source: &str) -> Index {
    parse(format, source, snapshot(format, source)).unwrap()
}

fn selected<'a>(index: &Index, source: &'a str, path: &str) -> &'a str {
    let entries = index.matches(path).unwrap();
    assert_eq!(entries.len(), 1, "{path}: {entries:?}");
    &source[entries[0].start_byte..entries[0].end_byte]
}

#[test]
fn json_paths_escape_keys_and_select_exact_source_units() {
    let source = r#"{ "a/b": {"~": [{"": "秘密"}, {}, []]}, "a\u002fb": 2, "line\nkey": true }"#;
    let idx = index(Format::Json, source);
    assert!(idx.complete, "{:?}", idx.notes);
    assert_eq!(idx.entries[0].qualified, "");
    assert_eq!(idx.entries[0].kind, "object");
    assert_eq!(idx.matches("/a~1b").unwrap().len(), 2);
    assert!(idx.matches("/a~1b/~0/0").unwrap_err().contains("Ambiguous"));
    let leaf = idx
        .entries
        .iter()
        .find(|e| e.qualified == "/a~1b/~0/0/")
        .unwrap();
    assert_eq!(selected(&idx, source, &leaf.id), r#""": "秘密""#);
    assert_eq!(leaf.depth, 5);
    assert_eq!(leaf.kind, "string");
    assert_eq!(selected(&idx, source, "/line\nkey"), r#""line\nkey": true"#);
    assert!(idx.entries.iter().all(|e| !e.signature.contains("秘密")));
    for invalid in ["a/b", "#", "/~", "/~2"] {
        assert!(idx.matches(invalid).is_err(), "{invalid}");
    }
}

#[test]
fn json_empty_keys_roots_arrays_and_scalars() {
    let source = r#"{"": {"0": [null, false, -1.2e+3]}, "a~1": 5}"#;
    let idx = index(Format::Json, source);
    assert!(idx.complete, "{idx:?}");
    assert_eq!(selected(&idx, source, ""), source);
    assert_eq!(selected(&idx, source, "//0/1"), "false");
    assert_eq!(selected(&idx, source, "/a~01"), r#""a~1": 5"#);
    assert!(idx.matches("//0/01").unwrap().is_empty());
    for source in ["{}", "[]", "null", "123", r#""root""#, "[{}, []]"] {
        let idx = index(Format::Json, source);
        assert!(idx.complete, "{source}: {:?}", idx.notes);
        assert_eq!(selected(&idx, source, ""), source);
    }
}

#[test]
fn json_positive_exponents_keep_original_ranges_and_string_spelling() {
    let source = r#"[1e+3, -1.2E+03, 1e-3, 0e+0, "e+3\\\"E+4"]"#;
    let idx = index(Format::Json, source);
    assert!(idx.complete, "{:?}", idx.notes);
    for (i, expected) in ["1e+3", "-1.2E+03", "1e-3", "0e+0", r#""e+3\\\"E+4""#]
        .iter()
        .enumerate()
    {
        assert_eq!(selected(&idx, source, &format!("/{i}")), *expected);
    }
}

#[test]
fn json_permissive_grammar_does_not_claim_strict_json_is_complete() {
    for source in [
        "",
        "{} {}",
        "{} // comment",
        "{\"x\": 1.}",
        r#"{"bad":"\x"}"#,
        r#"{"bad":"\uZZZZ"}"#,
        "{\"bad\":\"literal\tcontrol\"}",
        "{\"x\":]",
        "[1,]",
        "{\u{00a0}\"key\": 1}",
        "{}\u{000b}",
    ] {
        let idx = index(Format::Json, source);
        assert!(!idx.complete, "{source:?}");
        assert!(!idx.notes.is_empty());
    }
    let source = format!("[{}]", "9".repeat(400));
    assert!(index(Format::Json, &source).complete);
}

#[test]
fn yaml_stream_documents_blocks_aliases_and_comments_are_literal() {
    let source = "# stream\n---\nbase: &base\n  count: 1 # keep\nitems:\n  - name: first\n    script: |\n      echo one\n      echo two\n  - *base\ncopy:\n  <<: *base\nempty:\n---\n'other/key': {nested: [true, {}, []]}\n...\n";
    let idx = index(Format::Yaml, source);
    assert!(idx.complete, "{:?}", idx.notes);
    assert_eq!(selected(&idx, source, ""), source);
    assert!(selected(&idx, source, "/0").starts_with("---\n"));
    assert!(selected(&idx, source, "/1").ends_with("...\n"));
    assert_eq!(
        selected(&idx, source, "/0/base"),
        "base: &base\n  count: 1 # keep\n"
    );
    assert_eq!(
        selected(&idx, source, "/0/base/count"),
        "  count: 1 # keep\n"
    );
    assert_eq!(
        selected(&idx, source, "/0/items/0/script"),
        "    script: |\n      echo one\n      echo two\n"
    );
    assert_eq!(selected(&idx, source, "/0/items/1"), "  - *base\n");
    assert_eq!(selected(&idx, source, "/0/copy/<<"), "  <<: *base\n");
    assert!(idx.matches("/0/copy/count").unwrap().is_empty());
    assert_eq!(idx.matches("/0/items/1").unwrap()[0].kind, "alias");
    assert_eq!(idx.matches("/0/empty").unwrap()[0].kind, "null");
    assert_eq!(
        idx.matches("/1/other~1key/nested/0").unwrap()[0].kind,
        "boolean"
    );
    assert_eq!(
        idx.matches("/1/other~1key/nested/1").unwrap()[0].kind,
        "mapping"
    );
    assert_eq!(
        idx.matches("/1/other~1key/nested/2").unwrap()[0].kind,
        "sequence"
    );
    assert!(idx.entries.iter().all(|e| !e.signature.contains("echo")));
}

#[test]
fn yaml_decoded_keys_duplicate_ancestors_and_unsupported_complex_keys() {
    let source =
        "'a/b': {x: 1}\n\"a\\x2fb\": {y: 2}\n'it''s': value\n\"line\\nkey\": 3\n'': null\n1: one\n";
    let idx = index(Format::Yaml, source);
    assert!(idx.complete, "{:?}", idx.notes);
    assert_eq!(idx.matches("/0/a~1b").unwrap().len(), 2);
    assert!(idx.matches("/0/a~1b/x").is_err());
    assert_eq!(idx.matches("/0/it's").unwrap().len(), 1);
    assert_eq!(idx.matches("/0/line\nkey").unwrap().len(), 1);
    assert_eq!(idx.matches("/0/").unwrap().len(), 1);
    assert_eq!(idx.matches("/0/1").unwrap().len(), 1);
    for source in [
        "? [a, b]\n: complex\n",
        "base: &key key\n*key: value\n",
        "!custom key: value\n",
        "!!str true: value\n",
        "bad: [a, b\n",
    ] {
        let idx = index(Format::Yaml, source);
        assert!(!idx.complete, "{source}: {:?}", idx.entries);
    }
}

#[test]
fn yaml_empty_documents_flow_pairs_and_implicit_nulls() {
    for source in [
        "",
        "\n\n",
        "\n\nkey: value\n",
        "\r\n\r\n---\nkey: value\r\n",
        "# only a comment\n",
        "---\n",
        "---\n...\n---\n",
        "[a: b, c: d]",
        "{foo, bar:}",
        "-\n- null\n",
    ] {
        let idx = index(Format::Yaml, source);
        assert!(idx.complete, "{source}: {:?}", idx.notes);
        assert_eq!(idx.entries[0].start_byte, 0);
        assert_eq!(idx.entries[0].start_line, 1);
        assert_eq!(idx.entries[0].end_byte, source.len());
        assert_eq!(selected(&idx, source, ""), source);
    }
    let source = "[a: b, c: d]";
    let idx = index(Format::Yaml, source);
    assert_eq!(selected(&idx, source, "/0/0/a"), "a: b");
}

#[test]
fn yaml_block_scalar_selection_stops_before_following_comment() {
    let source = "first: |\n  body\n# next documentation\nnext: value\n";
    let end = source.find('#').unwrap();
    assert_eq!(data_values::yaml_span(0..end, source), 0..end);
    for gap in ["# next documentation\n", "\n"] {
        let source = format!("first: |\n  body\n{gap}next: value\n");
        let idx = index(Format::Yaml, &source);
        assert!(idx.complete, "{:?}", idx.notes);
        assert_eq!(selected(&idx, &source, "/0/first"), "first: |\n  body\n");
    }
}

#[test]
fn yaml_anchored_scalar_keys_use_value_spelling() {
    let source = "? &k 1\n: first\n'1': second\n? &b true\n: yes\n? &n null\n: empty\n";
    let idx = index(Format::Yaml, source);
    assert!(idx.complete, "{:?}", idx.notes);
    assert_eq!(idx.matches("/0/1").unwrap().len(), 2);
    assert_eq!(idx.matches("/0/true").unwrap().len(), 1);
    assert_eq!(idx.matches("/0/null").unwrap().len(), 1);
    assert!(idx.entries.iter().all(|e| !e.qualified.contains('&')));
}

#[test]
fn data_depth_and_width_limits_are_explicit_without_recursive_walks() {
    let source = format!("{}0{}", "[".repeat(600), "]".repeat(600));
    let idx = index(Format::Json, &source);
    assert!(!idx.complete); // JSON Pointer length limit, rather than recursion/stack overflow.
    assert!(idx.notes.iter().any(|n| n.contains("path exceeds")));
    let source = format!("[{}]", vec!["0"; MAX_ENTRIES + 1].join(","));
    let idx = index(Format::Json, &source);
    // Width overflow keeps the first members and stays selectable.
    assert!(idx.complete, "{:?}", idx.notes);
    assert_eq!(idx.entries.len(), MAX_ENTRIES);
    assert!(idx.notes.iter().any(|n| n.contains("budget")));
    assert_eq!(idx.matches("/9998").unwrap().len(), 1);
    assert!(idx.matches("/9999").unwrap().is_empty());
}

#[test]
fn data_extensions_and_snapshot_formats() {
    for path in ["file.JSON", "file.yaml", "file.YML"] {
        assert!(Format::for_path(Path::new(path)).unwrap().is_data());
    }
    assert!(Format::for_path(Path::new("file.jsonc")).is_err());
    assert_ne!(snapshot(Format::Json, "{}"), snapshot(Format::Yaml, "{}"));
}
