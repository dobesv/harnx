use super::*;

pub(super) async fn read(server: &FsServer, path: &Path, mut args: Value) -> CallToolResult {
    args["path"] = json!(path_string(path));
    server
        .read_file_impl(serde_json::from_value(args).unwrap(), ResultStyle::Script)
        .await
        .unwrap()
}

#[tokio::test]
async fn outline_pages_depth_cache_and_stale_selection() {
    let dir = TestDir::new();
    let path = write_fixture(
        &dir,
        "guide.md",
        "# Guide\n## A\nfirst\n### Child\nchild\n## A\nsecond\n",
    );
    let server = make_server(dir.path());
    let page = read(&server, &path, json!({"view":"outline", "limit":2})).await;
    let fields = page.structured_content.unwrap();
    assert_eq!(fields["entries"].as_array().unwrap().len(), 2);
    assert_eq!(fields["next_offset"], 3);
    assert_eq!(fields["omitted_entries"], 2);
    assert_eq!(fields["cache_hit"], false);
    let id = fields["entries"][1]["id"].as_str().unwrap();
    let selected = read(&server, &path, json!({"select": id})).await;
    assert_eq!(
        selected.structured_content.unwrap()["text"],
        "## A\nfirst\n### Child\nchild\n"
    );
    let next = read(&server, &path, json!({"view":"outline", "offset":3}))
        .await
        .structured_content
        .unwrap();
    assert_eq!(next["entries"][0]["name"], "Child");
    assert_eq!(next["cache_hit"], true);
    let shallow = read(&server, &path, json!({"view":"outline", "max_depth":2}))
        .await
        .structured_content
        .unwrap();
    assert_eq!(shallow["entries"].as_array().unwrap().len(), 3);
    assert_eq!(shallow["omitted_entries"], 1);
    let ambiguous = read(&server, &path, json!({"select":"A"})).await;
    assert_eq!(ambiguous.is_error, Some(true));
    assert!(text_content(&ambiguous).contains(id));
    std::fs::write(&path, "# Guide\n## B\nchanged\n").unwrap();
    let stale = read(&server, &path, json!({"select":id})).await;
    assert!(text_content(&stale).contains("Stale"));
    let updated = read(&server, &path, json!({"view":"outline"}))
        .await
        .structured_content
        .unwrap();
    // The stale-ID request parsed and cached the new snapshot before refusing it.
    assert_eq!(updated["cache_hit"], true);
    assert_eq!(updated["entries"][1]["name"], "B");
    assert_ne!(updated["snapshot"], fields["snapshot"]);
}

#[tokio::test]
async fn selected_source_continues_without_losing_bytes() {
    let dir = TestDir::new();
    let source = "before\r\n# Selected\r\néééééééééééééééé\r\nend without newline";
    let path = write_fixture(&dir, "guide.md", source);
    let server = make_server(dir.path());
    let mut combined = String::new();
    let mut byte_offset = 0;
    loop {
        let page = read(
            &server,
            &path,
            json!({"select":"Selected", "byte_offset":byte_offset, "max_output_bytes":11}),
        )
        .await
        .structured_content
        .unwrap();
        let text = page["text"].as_str().unwrap();
        assert!(text.len() <= 11);
        combined.push_str(text);
        let Some(next) = page["next_byte_offset"].as_u64() else {
            break;
        };
        assert!(next > byte_offset);
        byte_offset = next;
    }
    assert_eq!(combined, &source[source.find("# Selected").unwrap()..]);
    let lines = read(
        &server,
        &path,
        json!({"select":"Selected", "offset":2, "limit":1, "line_numbers":true}),
    )
    .await
    .structured_content
    .unwrap();
    assert!(lines["text"].as_str().unwrap().starts_with("3: é"));
    assert_eq!(lines["start_line"], 3);
    assert_eq!(lines["end_line"], 3);
}

#[tokio::test]
async fn structural_reads_refuse_unsupported_invalid_and_partial_input() {
    let dir = TestDir::new();
    let server = make_server(dir.path());
    for (name, bytes, expected) in [
        ("plain.txt", &b"hello"[..], "ordinary content read"),
        ("bad.md", &b"# bad\xff"[..], "UTF-8"),
        ("nul.py", &b"# bad\0"[..], "UTF-8"),
    ] {
        let path = write_fixture(&dir, name, bytes);
        let result = read(&server, &path, json!({"view":"outline"})).await;
        assert_eq!(result.is_error, Some(true));
        assert!(text_content(&result).contains(expected));
    }
    let path = write_fixture(&dir, "broken.rs", "fn intact() {}\nfn broken( {\n");
    let page = read(&server, &path, json!({"view":"outline"}))
        .await
        .structured_content
        .unwrap();
    assert_eq!(page["parse_complete"], false);
    let result = read(&server, &path, json!({"select":"intact"})).await;
    assert_eq!(result.is_error, Some(true));
    assert!(text_content(&result).contains("complete syntax index"));
}

#[tokio::test]
async fn structural_options_preserve_read_authorization() {
    let dir = TestDir::new();
    let path = write_fixture(&dir, "guide.md", "# Private\n");
    let server = FsServer::new(ResolvedAllowlist::new());
    for options in [json!({"view":"outline"}), json!({"select":"Private"})] {
        let mut args = options;
        args["path"] = json!(path_string(&path));
        let result = server
            .read_file_impl(serde_json::from_value(args).unwrap(), ResultStyle::Script)
            .await;
        assert!(result.is_err());
    }
}

#[tokio::test]
async fn structural_model_output_keeps_ordinary_control_character_sanitization() {
    let dir = TestDir::new();
    let path = write_fixture(&dir, "guide.md", "# Guide\ncontrol: \u{1b}[31m\n");
    let server = make_server(dir.path());
    let args = json!({"path":path_string(&path), "select":"Guide"});
    let model = server
        .read_file_impl(serde_json::from_value(args).unwrap(), ResultStyle::Model)
        .await
        .unwrap();
    assert!(!text_content(&model).contains('\u{1b}'));
    let script = read(&server, &path, json!({"select":"Guide"}))
        .await
        .structured_content
        .unwrap();
    assert!(script["text"].as_str().unwrap().contains('\u{1b}'));
}

#[tokio::test]
async fn mcp_structural_reads_keep_script_and_model_audiences() {
    let dir = TestDir::new();
    let path = write_fixture(&dir, "guide.md", "# Guide\nbody\n");
    let connection = connect_server(make_server(dir.path()), vec![]).await;
    let peer = connection.client_service.peer();
    let args = json!({"path":path_string(&path),"view":"outline"});
    let request = CallToolRequestParams::new("read").with_arguments(tool_args(args.clone()));
    let model = peer.call_tool(request).await.unwrap();
    assert!(model.structured_content.is_none());
    assert!(text_content(&model).contains("section Guide"));
    let toolset = crate::FsToolset::new(rwx_allowlist([dir.path().to_path_buf()]));
    let mut context = harnx_toolset::ToolInvocationContext::default();
    context
        .capabilities
        .insert(harnx_toolset::CAPABILITY_STRUCTURED_RESULT.to_string());
    let script = toolset
        .invoke_with_context(harnx_toolset::ToolInvocation {
            tool: "read".into(),
            args,
            context,
            cancel: tokio_util::sync::CancellationToken::new(),
        })
        .await
        .unwrap();
    assert_eq!(script["structuredContent"]["entries"][0]["name"], "Guide");
}

#[tokio::test]
async fn structural_limits_and_conflicting_options_are_explicit() {
    let dir = TestDir::new();
    let path = write_fixture(&dir, "guide.md", "# Guide\nbody\n");
    let server = make_server(dir.path());
    let tiny = read(
        &server,
        &path,
        json!({"view":"outline", "max_output_bytes":1}),
    )
    .await;
    assert_eq!(tiny.is_error, Some(true));
    for mut options in [
        json!({"view":"outline", "offset":0}),
        json!({"view":"outline", "grep":"Guide"}),
        json!({"view":"outline", "select":"Guide"}),
        json!({"select":"Guide", "byte_offset":2, "offset":1}),
        json!({"select":"Guide", "byte_offset":13}),
        json!({"view":"outline", "offset":2}),
    ] {
        options["path"] = json!(path_string(&path));
        assert!(server
            .read_file_impl(
                serde_json::from_value(options).unwrap(),
                ResultStyle::Script
            )
            .await
            .is_err());
    }
    std::fs::write(&path, "x".repeat(crate::structure::MAX_SOURCE_BYTES + 1)).unwrap();
    let large = read(&server, &path, json!({"view":"outline"})).await;
    assert!(text_content(&large).contains("4 MiB"));
}

#[test]
fn structural_schema_exposes_a_plain_view_flag_and_nullable_continuations() {
    let spec = crate::builtin_tool_specs()
        .into_iter()
        .find(|s| s.name == "read")
        .unwrap();
    let view = &spec.input_schema["properties"]["view"];
    assert!(!view.to_string().contains("$ref"), "{view}");
    assert!(view.to_string().contains("outline"));
    for name in ["next_offset", "next_byte_offset"] {
        assert!(spec.output_schema().unwrap()["properties"][name]["type"]
            .as_array()
            .unwrap()
            .contains(&json!("null")));
    }
}

#[tokio::test]
async fn model_outline_budget_counts_only_model_rows() {
    let dir = TestDir::new();
    let path = write_fixture(&dir, "guide.md", "# Guide\nbody\n");
    let server = make_server(dir.path());
    let args = json!({"path":path_string(&path), "view":"outline", "max_output_bytes":100});
    let model = server
        .read_file_impl(serde_json::from_value(args).unwrap(), ResultStyle::Model)
        .await
        .unwrap();
    assert_ne!(model.is_error, Some(true));
    assert!(text_content(&model).contains("section Guide"));
}
