use super::*;
use std::sync::Arc;

fn build_index(format: Format, source: &str) -> Index {
    parse(format, source, snapshot(format, source)).unwrap()
}

fn source_for<'a>(index: &Index, source: &'a str, name: &str) -> &'a str {
    let matches = index.matches(name).unwrap();
    assert_eq!(matches.len(), 1, "{name}: {matches:?}");
    let entry = matches[0];
    &source[entry.start_byte..entry.end_byte]
}

#[test]
fn markdown_sections_exclude_examples_and_include_subtrees() {
    let source = "---\ntitle: Example\n---\n# Guide\nintro\n## Setup ##\ntext\n```md\n# Fake\n```\n~~~\n## Also fake\n~~~\n> # Quoted\n\n- item\n\n  ## Listed\n\nChild\n-----\nbody\n## End\ntail\n";
    let index = build_index(Format::Markdown, source);
    assert!(index.complete, "{:?}", index.notes);
    let names: Vec<_> = index.entries.iter().map(|e| e.name.as_str()).collect();
    // Fences are `code` rows; headings inside them stay examples.
    assert_eq!(
        names,
        ["Guide", "Setup", "code[1]", "code[2]", "Child", "End"]
    );
    assert_eq!(
        source_for(&index, source, "Setup"),
        &source[source.find("## Setup").unwrap()..source.find("Child\n").unwrap()]
    );
    assert_eq!(
        index.matches("Child").unwrap()[0].qualified,
        "Guide > Child"
    );
    assert_eq!(index.entries[2].qualified, "Guide > Setup > code[1]");
    assert_eq!(index.entries[2].signature, "md 7 B");
    assert_eq!(
        source_for(&index, source, "code[2]"),
        "~~~\n## Also fake\n~~~\n"
    );
    assert!(source_for(&index, source, "Guide").contains("## End\ntail"));
}

#[test]
fn markdown_data_fences_have_selectable_children() {
    let source = "# Report\n\n## Results\n\n```json\n{\"items\": [1, {\"a\": 2}], \"ok\": true}\n```\n\n```yaml\nname: x\nlist:\n  - 1\n```\n\n```json\n{broken\n```\n";
    let index = build_index(Format::Markdown, source);
    assert!(index.complete, "{:?}", index.notes);
    let rows: Vec<_> = index
        .entries
        .iter()
        .map(|e| (e.kind, e.qualified.as_str(), e.signature.as_str()))
        .collect();
    assert_eq!(
        rows,
        [
            ("section", "Report", "Report"),
            ("section", "Report > Results", "Results"),
            ("code", "Report > Results > code[1]", "json object{2} 36 B"),
            (
                "array",
                "Report > Results > code[1]#/items",
                "\"items\": array[2] 22 B"
            ),
            (
                "number",
                "Report > Results > code[1]#/items/0",
                "\"0\": number"
            ),
            (
                "object",
                "Report > Results > code[1]#/items/1",
                "\"1\": object{1} 8 B"
            ),
            (
                "number",
                "Report > Results > code[1]#/items/1/a",
                "\"a\": number"
            ),
            (
                "boolean",
                "Report > Results > code[1]#/ok",
                "\"ok\": boolean"
            ),
            (
                "code",
                "Report > Results > code[2]",
                "yaml documents[1] 20 B"
            ),
            (
                "mapping",
                "Report > Results > code[2]#/0",
                "\"0\": mapping{2} 20 B"
            ),
            (
                "string",
                "Report > Results > code[2]#/0/name",
                "\"name\": string"
            ),
            (
                "sequence",
                "Report > Results > code[2]#/0/list",
                "\"list\": sequence[1] 12 B"
            ),
            (
                "number",
                "Report > Results > code[2]#/0/list/0",
                "\"0\": number"
            ),
            ("code", "Report > Results > code[3]", "json 8 B"),
        ]
    );
    // Exact source bytes by full path, by suffix path and by ID.
    assert_eq!(
        source_for(&index, source, "Report > Results > code[1]#/items/1"),
        "{\"a\": 2}"
    );
    assert_eq!(source_for(&index, source, "code[1]#/items/1/a"), "\"a\": 2");
    assert_eq!(
        source_for(&index, source, "code[2]#/0/list"),
        "list:\n  - 1\n"
    );
    let id = index.entries[3].id.clone();
    assert_eq!(
        source_for(&index, source, &id),
        "\"items\": [1, {\"a\": 2}]"
    );
    // Data children never match bare names; sections keep their ranges.
    assert!(index.matches("items").unwrap().is_empty());
    assert!(source_for(&index, source, "Results").ends_with("{broken\n```\n"));
}

#[test]
fn markdown_duplicate_titles_and_crlf_setext_are_unambiguous_by_id() {
    let source = "Title\r\n=====\r\n## Same\r\nfirst\r\n## Same\r\nsecond";
    let index = build_index(Format::Markdown, source);
    assert!(index.complete);
    assert_eq!(index.matches("Same").unwrap().len(), 2);
    assert_eq!(index.matches("Title > Same").unwrap().len(), 2);
    assert_eq!(
        source_for(&index, source, &index.entries[2].id),
        "## Same\r\nsecond"
    );
}

#[test]
fn rust_definitions_include_docs_attributes_and_nested_signatures() {
    let source = "pub mod config {\n/// Settings\n#[derive(Debug)]\npub struct Config {}\nimpl Config {\n    /// Choose tools\n    #[inline]\n    pub fn select_tools(\n        &self,\n        names: &[String],\n    ) -> usize { names.len() }\n}\npub trait Choose { fn choose(&self); }\nimpl Choose for Config { fn choose(&self) {} }\npub enum Mode { One, Two }\n}\n";
    let index = build_index(Format::Rust, source);
    assert!(index.complete);
    assert_eq!(index.matches("Config").unwrap().len(), 2);
    assert!(source_for(&index, source, &index.entries[1].id)
        .starts_with("/// Settings\n#[derive(Debug)]"));
    let selected = source_for(&index, source, "Config::select_tools");
    assert!(selected.starts_with("    /// Choose tools\n    #[inline]"));
    assert!(selected.ends_with("names.len() }\n"));
    let method = index.matches("Config::select_tools").unwrap()[0];
    assert!(method.signature.contains("names: &[String]"));
    assert!(!method.signature.contains("names.len()"));
    assert_eq!(index.matches("choose").unwrap().len(), 2);
    assert!(source_for(&index, source, "Config as Choose::choose").contains("fn choose"));
}

#[test]
fn python_decorators_docstrings_and_nested_definitions() {
    let source = "@dataclass\nclass Config:\n    \"\"\"Settings documentation.\"\"\"\n    @cached\n    def read(\n        self, name: str\n    ) -> str:\n        \"\"\"Read docs.\"\"\"\n        def nested():\n            return name\n        return nested()\n\ndef read():\n    pass\n";
    let index = build_index(Format::Python, source);
    assert!(index.complete);
    assert!(source_for(&index, source, "Config").starts_with("@dataclass\n"));
    assert!(source_for(&index, source, "Config.read").starts_with("    @cached\n"));
    assert!(source_for(&index, source, "Config.read").contains("Read docs."));
    assert!(source_for(&index, source, "Config.read.nested").starts_with("        def nested"));
    assert_eq!(index.matches("read").unwrap().len(), 2);
    assert!(index
        .entries
        .iter()
        .all(|e| !e.signature.contains("Read docs.")));
}

#[test]
fn typescript_tsx_components_methods_types_and_multiline_signatures() {
    let source = "interface Props { name: string; read(): string; }\ntype Name = string;\nclass Config {\n  read(\n    name: string\n  ): string { return name; }\n  arrow = (n: number) => n + 1;\n}\n/** Component docs */\nexport const Panel = (\n  props: Props\n) => { return <div>{props.name}</div>; };\nexport const Memo = React.memo((props: Props) => <Panel {...props} />);\nexport function named(n: number): number { return n; }\n";
    let index = build_index(Format::Tsx, source);
    assert!(index.complete, "{:?}", index.notes);
    for name in [
        "Props",
        "Name",
        "Config",
        "Config::read",
        "Config::arrow",
        "Panel",
        "Memo",
        "named",
    ] {
        assert_eq!(index.matches(name).unwrap().len(), 1, "{name}");
    }
    assert!(source_for(&index, source, "Panel").starts_with("/** Component docs */\nexport const"));
    let panel = index.matches("Panel").unwrap()[0];
    assert!(panel.signature.contains("props: Props"));
    assert!(!panel.signature.contains("<div>"));
    let ts = build_index(
        Format::TypeScript,
        "export interface API {}\nexport type Id = string;\n",
    );
    assert!(ts.complete);
    assert_eq!(ts.entries.len(), 2);
}

#[test]
fn malformed_sources_are_explicitly_partial() {
    for (format, source) in [
        (Format::Rust, "fn broken( {"),
        (Format::Python, "def broken(:\n"),
        (Format::TypeScript, "interface Broken { read(;"),
    ] {
        let index = build_index(format, source);
        assert!(!index.complete, "{format:?}");
        assert!(!index.notes.is_empty());
    }
}

#[test]
fn snapshots_bind_ids_to_dirty_content_and_format() {
    let before = build_index(Format::Rust, "fn first() {}\n");
    let after = build_index(Format::Rust, "fn other() {}\n");
    assert!(after
        .matches(&before.entries[0].id)
        .unwrap_err()
        .contains("Stale"));
    assert_ne!(snapshot(Format::TypeScript, ""), snapshot(Format::Tsx, ""));
    assert!(before.matches("v1-invalid").unwrap().is_empty());
}

#[test]
fn cache_reuses_and_evicts_bounded_indexes() {
    let mut cache = IndexCache::default();
    let first = Arc::new(build_index(Format::Rust, "fn first() {}"));
    cache.insert(first.clone());
    assert!(Arc::ptr_eq(&cache.get(&first.snapshot).unwrap(), &first));
    for n in 0..16 {
        cache.insert(Arc::new(build_index(
            Format::Rust,
            &format!("fn f{n}() {{}}"),
        )));
    }
    assert!(cache.get(&first.snapshot).is_none());
}

#[test]
fn concurrent_cache_inserts_retain_one_index_per_snapshot() {
    let mut cache = IndexCache::default();
    let first = Arc::new(build_index(Format::Rust, "fn first() {}"));
    cache.insert(first.clone());
    for n in 0..15 {
        let current = Arc::new(build_index(Format::Rust, &format!("fn f{n}() {{}}")));
        // Simulate completed concurrent parses of an already cached snapshot.
        cache.insert(current.clone());
        cache.insert(current);
    }
    assert!(cache.get(&first.snapshot).is_some());
}

#[test]
fn indented_markdown_boundaries_and_version_like_titles() {
    let source = "# v1-api: overview\nbody\n   ## v1-migration\nmore\n  ## Next\nend";
    let index = build_index(Format::Markdown, source);
    assert_eq!(index.entries.len(), 3);
    assert_eq!(
        source_for(&index, source, "v1-migration"),
        "   ## v1-migration\nmore\n"
    );
    assert_eq!(index.entries[1].end_line, 4);
    assert!(source_for(&index, source, "v1-api: overview").starts_with("# v1-api"));
}

#[test]
fn code_comments_attach_with_language_specific_blank_line_rules() {
    let python = "# License\n\n# Function documentation\ndef read():\n    pass\n";
    let index = build_index(Format::Python, python);
    assert_eq!(
        source_for(&index, python, "read"),
        "# Function documentation\ndef read():\n    pass\n"
    );
    let rust = "/// Function docs\n\n#[inline]\n\nfn read() {}\n";
    let index = build_index(Format::Rust, rust);
    assert_eq!(source_for(&index, rust, "read"), rust);
}

#[test]
fn index_entry_budget_is_never_reported_as_complete() {
    let source = "# Entry\n".repeat(MAX_ENTRIES + 1);
    let index = build_index(Format::Markdown, &source);
    assert!(!index.complete);
    assert!(index.entries.len() <= MAX_ENTRIES);
    assert!(index.notes.iter().any(|s| s.contains("budget")));
}

#[test]
fn typescript_nested_component_wrappers_and_object_types_omit_bodies() {
    let source = "type Props = { name: string };\nconst Wrapped = memo(forwardRef((props: Props) => <div>{props.name}</div>));\n";
    let index = build_index(Format::Tsx, source);
    assert!(index.complete);
    assert_eq!(index.entries[0].signature, "type Props =");
    let wrapped = index.matches("Wrapped").unwrap()[0];
    assert!(wrapped.signature.contains("props: Props"));
    assert!(!wrapped.signature.contains("<div>"));
    assert!(source_for(&index, source, "Wrapped").contains("<div>"));
}

#[test]
fn markdown_empty_headings_and_literal_hashes_keep_selectable_ids() {
    let source = "# ###\n## literal#\n## escaped \\###\n";
    let index = build_index(Format::Markdown, source);
    assert_eq!(index.entries[0].name, "(untitled)");
    assert_eq!(index.entries[1].name, "literal#");
    assert_eq!(index.entries[2].name, "escaped \\###");
    assert_eq!(source_for(&index, source, &index.entries[0].id), source);
}

#[test]
fn index_versions_recognize_and_reject_old_and_longer_version_ids() {
    let index = build_index(Format::Markdown, "# Heading\n");
    let current = &index.entries[0].id;
    assert_eq!(index.matches(current).unwrap().len(), 1);
    for version in ["v0", "v1", "v2", "v10"]
        .into_iter()
        .filter(|&version| version != INDEX_VERSION)
    {
        let old = current.replacen(INDEX_VERSION, version, 1);
        assert!(id_snapshot(&old).is_some());
        assert!(index.matches(&old).unwrap_err().contains("index version"));
    }
}

#[test]
fn deep_expressions_keep_following_definitions_selectable() {
    let source = format!(
        "fn deep() {{ value{}; }}\nfn after() {{}}\n",
        ".next()".repeat(100)
    );
    let index = build_index(Format::Rust, &source);
    assert!(index.complete, "{:?}", index.notes);
    assert_eq!(source_for(&index, &source, "after"), "fn after() {}\n");
}

#[test]
fn component_comparator_is_not_the_wrapped_function_signature() {
    for (base, expected) in [
        ("BaseComponent", "BaseComponent"),
        ("getBase()", "getBase()"),
        ("(getBase())", "getBase()"),
    ] {
        let source = format!(
            "const Panel = React.memo({base}, (prev, next) => {{ return prev === next; }});\n"
        );
        let index = build_index(Format::Tsx, &source);
        let signature = &index.matches("Panel").unwrap()[0].signature;
        assert!(signature.contains(expected));
        assert!(!signature.contains("prev"));
        assert_eq!(source_for(&index, &source, "Panel"), source);
    }
}

#[test]
fn parenthesized_and_asserted_components_keep_body_free_signatures() {
    for value in [
        "(((props: Props) => <div />))",
        "((props: Props) => <div />) as FC<Props>",
        "React.memo((((props: Props) => <div />)))",
    ] {
        let source = format!("const Panel = {value};\n");
        let index = build_index(Format::Tsx, &source);
        assert!(index.complete);
        let signature = &index.matches("Panel").unwrap()[0].signature;
        assert!(signature.contains("props: Props"));
        assert!(!signature.contains("<div"));
        assert_eq!(source_for(&index, &source, "Panel"), source);
    }
}

#[test]
fn rust_macro_outlines_omit_rules_and_expansions() {
    let source = "macro_rules! sample { () => { expansion(); } }\n";
    let index = build_index(Format::Rust, source);
    assert_eq!(index.entries[0].signature, "macro_rules! sample {");
    assert_eq!(source_for(&index, source, "sample"), source);
}

#[test]
fn public_parse_rejects_invalid_snapshots_and_unbounded_sources() {
    let source = "# Heading\ntext\n";
    for key in [
        String::new(),
        "short".into(),
        "é".repeat(36),
        snapshot(Format::Rust, source),
        snapshot(Format::Markdown, "different"),
    ] {
        assert!(parse(Format::Markdown, source, key).is_err());
    }
    for source in ["x".repeat(MAX_SOURCE_BYTES + 1), "# NUL\0".into()] {
        assert!(parse(
            Format::Markdown,
            &source,
            snapshot(Format::Markdown, &source)
        )
        .is_err());
    }
}

#[test]
fn public_selection_rejects_mismatched_source_and_invalid_entry_ranges() {
    use crate::navigation::{select, NavigationOptions};
    let source = "# Heading\n日本語\n";
    let mut index = parse(Format::Markdown, source, snapshot(Format::Markdown, source)).unwrap();
    let options = NavigationOptions::default();
    for other in ["", "# Heading\nabcdefghi\n", "# Heading\n日本文\n"] {
        assert!(select(other, &index, "Heading", &options).is_err());
    }
    for (start, end) in [(0, source.len() + 1), (11, source.len()), (source.len(), 0)] {
        index.entries[0].start_byte = start;
        index.entries[0].end_byte = end;
        assert!(matches!(
            select(source, &index, "Heading", &options),
            Err(crate::navigation::NavigationError::Internal(_))
        ));
    }
}

#[test]
fn public_navigation_rejects_mode_conflicts() {
    use crate::navigation::{outline, select, NavigationError, NavigationOptions};
    let source = "# Heading\ntext\n";
    let index = build_index(Format::Markdown, source);
    for options in [
        NavigationOptions {
            max_depth: Some(1),
            ..Default::default()
        },
        NavigationOptions {
            offset: Some(1),
            byte_offset: Some(0),
            ..Default::default()
        },
    ] {
        assert!(matches!(
            select(source, &index, "Heading", &options),
            Err(NavigationError::InvalidOptions(_))
        ));
    }
    let options = NavigationOptions {
        byte_offset: Some(0),
        ..Default::default()
    };
    assert!(matches!(
        outline(&index, false, &options, false),
        Err(NavigationError::InvalidOptions(_))
    ));
    // Filesystem reads supply their common line_numbers default in outline mode.
    let options = NavigationOptions {
        line_numbers: Some(true),
        ..Default::default()
    };
    assert!(outline(&index, false, &options, false).is_ok());
}

#[test]
fn navigation_summaries_sanitize_metadata_without_changing_source() {
    use crate::navigation::{outline, select, NavigationOptions};
    let source = r#"{"a\nb\u001b[31m": "keep\u001b[32m"}"#;
    let index = build_index(Format::Json, source);
    let options = NavigationOptions {
        source_name: "file\n\u{1b}[31m.json".into(),
        ..Default::default()
    };
    let selected = select(source, &index, "/a\nb\u{1b}[31m", &options).unwrap();
    assert_eq!(selected.fields["text"], &source[1..source.len() - 1]);
    for page in [selected, outline(&index, false, &options, true).unwrap()] {
        assert!(
            !page.summary.contains(['\n', '\r', '\t', '\u{1b}']),
            "{:?}",
            page.summary
        );
    }
}
