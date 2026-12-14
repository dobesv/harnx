use super::*;

#[tokio::test]
async fn recovery_arguments_survive_sanitization_without_changing_values() {
    let outline = OverflowOutline::prepare("{\"key\":1}", None).await.unwrap();
    let page = outline.page(1).unwrap();
    let path = "a\u{fffd}\u{85}\n\"\\.json";
    let text = text(&page, "read", &json!({"path":path}));
    assert_eq!(text, sanitize_output_text(&text));
    let args = text
        .split("Read original source with read ")
        .nth(1)
        .unwrap()
        .lines()
        .next()
        .unwrap()
        .strip_suffix('.')
        .unwrap();
    let args: Value = serde_json::from_str(args).unwrap();
    assert_eq!(args["path"], path);
}

#[test]
fn explicit_controls_and_script_contract_take_precedence() {
    assert_eq!(
        OverflowMode::resolve(None, false, false).unwrap(),
        OverflowMode::Auto
    );
    assert_eq!(
        OverflowMode::resolve(Some(OverflowMode::Auto), true, false).unwrap(),
        OverflowMode::HeadTail
    );
    assert_eq!(
        OverflowMode::resolve(Some(OverflowMode::Outline), false, true).unwrap(),
        OverflowMode::HeadTail
    );
    assert!(OverflowMode::resolve(Some(OverflowMode::Outline), true, false).is_err());
    let absent: Option<OverflowMode> = serde_json::from_str("null").unwrap();
    assert_eq!(
        OverflowMode::resolve(absent, false, false).unwrap(),
        OverflowMode::Auto
    );
}

#[tokio::test]
async fn detection_is_conservative_and_only_complete_useful_documents_qualify() {
    for source in [
        "ordinary output\n",
        "note: a\nresult: b\n",
        "{}",
        "42",
        "{\"x\":",
        "[INFO] x\n[WARN] y\n",
    ] {
        assert!(
            OverflowOutline::prepare(source, None).await.is_none(),
            "{source}"
        );
    }
    for (source, expected) in [
        ("{\"x\":1}", Format::Json),
        ("---\na: 1\nb: 2\n", Format::Yaml),
        ("# Main\nbody\n## Next\n", Format::Markdown),
        ("{\"a\":1}\n{\"a\":2}\n", Format::Ndjson),
        ("{\"x\":1}\nerror: failed", Format::Mixed),
        ("[INFO] start\n[1, 2]\n[INFO] done\n", Format::Mixed),
    ] {
        assert_eq!(
            OverflowOutline::prepare(source, None)
                .await
                .unwrap()
                .index
                .format,
            expected
        );
    }
    assert!(OverflowOutline::prepare("value: 42\n", Some(Format::Yaml))
        .await
        .is_some());
    assert!(
        OverflowOutline::prepare(&"x".repeat(MAX_SOURCE_BYTES + 1), Some(Format::Markdown))
            .await
            .is_none()
    );
    // Scalars have nothing to navigate, with or without a declared format.
    for (source, known) in [("\"just a string\"", Some(Format::Json)), ("42", None)] {
        assert!(
            OverflowOutline::prepare(source, known).await.is_none(),
            "{source}"
        );
    }
}

#[tokio::test]
async fn whole_envelope_budget_keeps_ids_cursors_and_original_source() {
    let mut data = serde_json::Map::new();
    for i in 0..400 {
        data.insert(
            format!("{i}日本語\"\\{}", "é".repeat(160)),
            json!({"nested":{"leaf":i}}),
        );
    }
    let source = Value::Object(data).to_string();
    let outline = OverflowOutline::prepare(&source, Some(Format::Json))
        .await
        .unwrap();
    let build = |page: &NavigationPage| json!({"content":[{"text":text(page,"read",&json!({"path":"a\"\\file.json"}))}], "metadata":"notice"});
    for cap in [2048, 4096, 8192] {
        let fitted = outline.fit(cap, build).unwrap();
        assert!(serde_json::to_vec(&fitted).unwrap().len() <= cap);
        let text = fitted["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("outside this page"));
        assert!(text.contains("max_depth"));
        assert!(text.contains("offset"));
        let id = text
            .lines()
            .find(|line| line.starts_with("v3-"))
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap();
        let entry = outline
            .index
            .entries
            .iter()
            .find(|entry| entry.id == id)
            .unwrap();
        let selected =
            navigation::select(&source, &outline.index, id, &NavigationOptions::default()).unwrap();
        assert!(source[entry.start_byte..entry.end_byte]
            .starts_with(selected.fields["text"].as_str().unwrap()));
    }
    assert!(outline.fit(20, build).is_none());
    let page = navigation::outline(
        &outline.index,
        false,
        &NavigationOptions {
            limit: Some(2),
            max_depth: Some(PREVIEW_DEPTH),
            ..Default::default()
        },
        false,
    )
    .unwrap();
    let next = page.fields["next_offset"].as_u64().unwrap() as usize;
    let second = navigation::outline(
        &outline.index,
        false,
        &NavigationOptions {
            offset: Some(next),
            limit: Some(2),
            max_depth: Some(PREVIEW_DEPTH),
            ..Default::default()
        },
        false,
    )
    .unwrap();
    assert_ne!(
        page.fields["entries"][0]["id"],
        second.fields["entries"][0]["id"]
    );
}

#[tokio::test]
async fn depth_limit_is_visible_and_labels_do_not_replace_source_ids() {
    let source = format!("{}0{}", "{\"branch\":".repeat(100), "}".repeat(100));
    let outline = OverflowOutline::prepare(&source, Some(Format::Json))
        .await
        .unwrap();
    let text = outline
        .fit(4096, |page| {
            text(page, "read", &json!({"path":"deep.json"}))
        })
        .unwrap();
    assert!(text.contains("hidden by max_depth"));
    assert!(text.contains("increase max_depth"));
    assert!(serde_json::to_vec(&text).unwrap().len() <= 4096);
}

#[test]
fn rendered_line_boundaries_and_sanitization_do_not_create_overflow() {
    let opts = TruncateOpts {
        max_output_bytes: 12,
        ..Default::default()
    };
    assert!(!read_exceeds("123456789", &opts, true));
    assert!(!read_exceeds("123456789\n", &opts, true));
    assert!(!read_exceeds("1234\u{1b}56789\u{fffd}", &opts, true));
    assert!(read_exceeds("1234567890", &opts, true));
    for text in [
        "#!/bin/bash\n# One\n# Two\n",
        "#===\n# One\n# Two\n",
        "####### Bad\n# One\n# Two\n",
    ] {
        assert_eq!(detect(text), None);
    }
}

#[tokio::test]
async fn frontmatter_deep_headings_and_expansion_keep_discovery_actionable() {
    let source = "---\ntitle: report\nauthor: someone\n---\n# Report\nintro\n## Details\nbody\n";
    let outline = OverflowOutline::prepare(source, None).await.unwrap();
    assert_eq!(outline.index.format, Format::Markdown);
    let outline = OverflowOutline::prepare(
        "#### Deep\nbody\n##### Child\nchild\n#### Next\nbody\n",
        None,
    )
    .await
    .unwrap();
    let page = outline.page(32).unwrap();
    assert_eq!(page.fields["outline_depth"], 4);
    assert_eq!(page.fields["entries"].as_array().unwrap().len(), 2);
    let text = text(&page, "read", &json!({"path":"deep.md"}));
    assert!(text.contains("\"max_depth\":5"), "{text}");
    let expanded = navigation::outline(
        &outline.index,
        false,
        &NavigationOptions {
            max_depth: Some(5),
            ..Default::default()
        },
        false,
    )
    .unwrap();
    assert!(
        expanded.fields["entries"].as_array().unwrap().len()
            > page.fields["entries"].as_array().unwrap().len()
    );
}

#[tokio::test]
async fn skipped_heading_levels_expand_to_real_entries_and_yaml_streams_stay_yaml() {
    let outline = OverflowOutline::prepare("# Top\nbody\n##### Deep\nbody\n", None)
        .await
        .unwrap();
    let page = outline.page(32).unwrap();
    assert_eq!(page.fields["next_depth"], 5);
    assert!(text(&page, "read", &json!({"path":"levels.md"})).contains("\"max_depth\":5"));
    let yaml="---\napiVersion: v1\nkind: ConfigMap\n---\n# Source: chart-a\n# Source: chart-b\napiVersion: v1\nkind: Service\n";
    assert_eq!(
        OverflowOutline::prepare(yaml, None)
            .await
            .unwrap()
            .index
            .format,
        Format::Yaml
    );
}

#[test]
fn error_mode_survives_script_and_explicit_selection_resolution() {
    for script in [false, true] {
        for selected in [false, true] {
            assert_eq!(
                OverflowMode::resolve(Some(OverflowMode::Error), selected, script).unwrap(),
                OverflowMode::Error
            );
        }
    }
    assert_eq!(
        serde_json::from_str::<OverflowMode>("\"error\"").unwrap(),
        OverflowMode::Error
    );
    assert!(schema()["enum"]
        .as_array()
        .unwrap()
        .contains(&json!("error")));
}

#[test]
fn strict_line_window_preserves_terminators_overlap_and_zero() {
    let source = "a\r\nb\nc";
    assert_eq!(line_window(source, None, None), source);
    assert_eq!(line_window(source, Some(1), Some(1)), "a\r\nc");
    assert_eq!(line_window(source, Some(2), Some(2)), source);
    assert_eq!(line_window(source, Some(0), Some(0)), "");
    assert_eq!(line_window(source, None, Some(1)), "c");
    assert_eq!(
        line_window(source, Some(usize::MAX), Some(usize::MAX)),
        source
    );
}

#[tokio::test]
async fn strict_navigation_checks_exact_source_and_explicit_safety_windows() {
    let source = "{\"target\":\"é\",\"other\":42}";
    let outline = OverflowOutline::prepare(source, Some(Format::Json))
        .await
        .unwrap();
    let expected = "\"target\":\"é\"";
    let mut options = NavigationOptions {
        on_overflow: Some(OverflowMode::Error),
        max_output_bytes: Some(expected.len()),
        ..Default::default()
    };
    let fit = navigation::select(source, &outline.index, "/target", &options).unwrap();
    assert_eq!(fit.fields["text"], expected);
    options.max_output_bytes = Some(expected.len() - 1);
    assert!(navigation::select(source, &outline.index, "/target", &options).is_err());

    let source = format!("# Big\n{}", "x\n".repeat(2200));
    let outline = OverflowOutline::prepare(&source, Some(Format::Markdown))
        .await
        .unwrap();
    options.max_output_bytes = Some(10000);
    assert!(navigation::select(&source, &outline.index, "Big", &options).is_err());
    options.limit = Some(100);
    assert_eq!(
        navigation::select(&source, &outline.index, "Big", &options)
            .unwrap()
            .fields["text"]
            .as_str()
            .unwrap()
            .lines()
            .count(),
        100
    );
}

#[tokio::test]
async fn strict_outline_requires_requested_rows_but_allows_explicit_page() {
    let source = serde_json::to_string(&(0..300).collect::<Vec<_>>()).unwrap();
    let outline = OverflowOutline::prepare(&source, Some(Format::Json))
        .await
        .unwrap();
    let mut options = NavigationOptions {
        on_overflow: Some(OverflowMode::Error),
        max_output_bytes: Some(100000),
        ..Default::default()
    };
    assert!(navigation::outline(&outline.index, false, &options, false).is_err());
    options.limit = Some(10);
    let page = navigation::outline(&outline.index, false, &options, false).unwrap();
    assert_eq!(page.fields["entries"].as_array().unwrap().len(), 10);
    let size = page.fields["text"].as_str().unwrap().len();
    options.max_output_bytes = Some(size);
    assert!(navigation::outline(&outline.index, false, &options, false).is_ok());
    options.max_output_bytes = Some(size - 1);
    assert!(navigation::outline(&outline.index, false, &options, false).is_err());
}
