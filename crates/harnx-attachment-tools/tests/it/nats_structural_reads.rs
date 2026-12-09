use super::*;

async fn read(ctx: &TestContext, url: &CidUrl, mut args: Value) -> Value {
    args["url"] = url.to_string().into();
    ctx.invoke_structured("attachment_read", args, None).await
}

fn fields(result: &Value) -> &Value {
    assert_eq!(result["isError"], false, "{result}");
    &result["structuredContent"]
}

#[tokio::test]
async fn supported_languages_return_original_selected_source_and_model_outlines() {
    let Some(ctx) = TestContext::start().await else {
        return;
    };
    for (case, (mime, hint, source, selector, expected)) in [
        (
            "text/markdown; charset=utf-8",
            None,
            "# Guide\nintro\n## Setup\n日本語\n## Other\nbye\n",
            "Guide > Setup",
            "## Setup\n日本語\n",
        ),
        (
            "text/plain",
            Some("rust"),
            "fn run() {\n    println!(\"hi\");\n}\n",
            "run",
            "fn run() {\n    println!(\"hi\");\n}\n",
        ),
        (
            "application/typescript",
            None,
            "export function run() { return 3; }\n",
            "run",
            "export function run() { return 3; }\n",
        ),
        (
            "text/plain",
            Some("tsx"),
            "function App() { return <div/>; }\n",
            "App",
            "function App() { return <div/>; }\n",
        ),
        (
            "text/x-python",
            None,
            "def run():\n    return 3\n",
            "run",
            "def run():\n    return 3\n",
        ),
        (
            "Application/JSON; charset=utf-8",
            None,
            "{\"a/b\": {\"x\": 2}, \"other\": 3}",
            "/a~1b/x",
            "\"x\": 2",
        ),
        (
            "application/x-yaml",
            None,
            "service:\n  port: 80 # keep\n",
            "/0/service/port",
            "  port: 80 # keep\n",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let url = media_url(&format!("{case:064x}"));
        put_media(&ctx.store, &url, source.as_bytes(), mime)
            .await
            .unwrap();
        let mut args = json!({"view":"outline"});
        if let Some(hint) = hint {
            args["language"] = hint.into();
        }
        let outline = read(&ctx, &url, args.clone()).await;
        let data = fields(&outline);
        assert_eq!(data["parse_complete"], true, "{mime}: {data}");
        assert!(!data["entries"].as_array().unwrap().is_empty(), "{mime}");
        let model = ctx
            .invoke(
                "attachment_read",
                {
                    args["url"] = url.to_string().into();
                    args
                },
                None,
            )
            .await;
        assert_eq!(model["isError"], false, "{model}");
        assert!(first_text(&model).contains("parse_complete=true"));
        assert!(model["structuredContent"].is_null());
        let mut select = json!({"select":selector});
        if let Some(hint) = hint {
            select["language"] = hint.into();
        }
        let selected = read(&ctx, &url, select).await;
        assert_eq!(fields(&selected)["text"], expected, "{mime}: {selected}");
    }
}

#[tokio::test]
async fn selection_continuations_are_relative_and_preserve_utf8() {
    let Some(ctx) = TestContext::start().await else {
        return;
    };
    let url = media_url(HASH_A);
    let source = "# Intro\nskip\n# Target\n日本語abcd\nsecond line\n# End\nno\n";
    put_media(&ctx.store, &url, source.as_bytes(), "text/markdown")
        .await
        .unwrap();
    let first = read(
        &ctx,
        &url,
        json!({"select":"Target", "max_output_bytes":13}),
    )
    .await;
    let mut page = fields(&first).clone();
    let id = page["selected_id"].clone();
    let mut assembled = page["text"].as_str().unwrap().to_string();
    while let Some(next) = page["next_byte_offset"].as_u64() {
        let result = read(
            &ctx,
            &url,
            json!({"select":id,"byte_offset":next,"max_output_bytes":13}),
        )
        .await;
        page = fields(&result).clone();
        assembled.push_str(page["text"].as_str().unwrap());
    }
    assert_eq!(assembled, "# Target\n日本語abcd\nsecond line\n");
    // Without select, exactly the same argument still means absolute attachment bytes.
    let ordinary = read(&ctx, &url, json!({"byte_offset":0,"byte_limit":8})).await;
    assert_eq!(fields(&ordinary)["text"], "# Intro\n");
    let relative_lines = read(&ctx, &url, json!({"select":"Target","offset":2,"limit":1})).await;
    assert_eq!(fields(&relative_lines)["text"], "日本語abcd\n");
    assert_eq!(fields(&relative_lines)["start_line"], 4);
    let invalid = read(&ctx, &url, json!({"select":"Target","byte_offset":10})).await;
    assert_error_contains(&invalid, "UTF-8 boundary");
}

#[tokio::test]
async fn outline_pagination_depth_and_schema_are_bounded() {
    let Some(ctx) = TestContext::start().await else {
        return;
    };
    let url = media_url(HASH_A);
    let source = "# One\na\n## Nested\nb\n# Two\nc\n# Three\nd\n";
    put_media(&ctx.store, &url, source.as_bytes(), "text/markdown")
        .await
        .unwrap();
    let first = read(
        &ctx,
        &url,
        json!({"view":"outline","limit":1,"max_depth":1}),
    )
    .await;
    let f = fields(&first);
    assert_eq!(f["entries"].as_array().unwrap().len(), 1);
    assert_eq!(f["next_offset"], 2);
    let second = read(
        &ctx,
        &url,
        json!({"view":"outline","offset":2,"limit":1,"max_depth":1}),
    )
    .await;
    assert_eq!(fields(&second)["entries"][0]["name"], "Two");
    let tools = ctx.toolset.tools();
    let schema = tools[0].output_schema().unwrap();
    for key in fields(&second).as_object().unwrap().keys() {
        assert!(schema["properties"].get(key).is_some(), "undeclared {key}");
    }
    for args in [
        json!({"view":"outline","max_output_bytes":1}),
        json!({"view":"outline","limit":0}),
        json!({"view":"outline","offset":100}),
    ] {
        let result = read(&ctx, &url, args).await;
        assert_eq!(result["isError"], true, "{result}");
    }
}

#[tokio::test]
async fn stale_ids_and_removed_objects_cannot_reuse_cached_indexes() {
    let Some(ctx) = TestContext::start().await else {
        return;
    };
    let url = media_url(HASH_A);
    put_media(&ctx.store, &url, b"# Old\ncontent\n", "text/markdown")
        .await
        .unwrap();
    let old = read(&ctx, &url, json!({"view":"outline"})).await;
    let id = fields(&old)["entries"][0]["id"].clone();
    let url = media_url(HASH_B);
    put_media(&ctx.store, &url, b"# New\nreplacement\n", "text/markdown")
        .await
        .unwrap();
    let stale = read(&ctx, &url, json!({"select":id})).await;
    assert_error_contains(&stale, "Stale outline ID");
    ctx.store.delete(url.kv_key()).await.unwrap();
    let missing = read(&ctx, &url, json!({"view":"outline"})).await;
    assert_error_contains(&missing, "attachment not found");
}

#[tokio::test]
async fn ambiguous_malformed_unsupported_and_conflicting_reads_fail_explicitly() {
    let Some(ctx) = TestContext::start().await else {
        return;
    };
    let url = media_url(HASH_A);
    for (case, (source, mime, args, expected)) in [
        (
            "# Same\na\n# Same\nb\n",
            "text/markdown",
            json!({"select":"Same"}),
            "Ambiguous select",
        ),
        (
            "{\"key\":1} garbage",
            "application/json",
            json!({"select":"/key"}),
            "complete syntax index",
        ),
        (
            "hello",
            "text/plain",
            json!({"view":"outline"}),
            "pass language",
        ),
        (
            "hello",
            "text/plain",
            json!({"view":"outline","language":"javascript"}),
            "Unsupported language",
        ),
        (
            "hello",
            "application/octet-stream",
            json!({"view":"outline","language":"markdown"}),
            "not image or binary",
        ),
        (
            "hello",
            "image/png",
            json!({"view":"outline","language":"markdown"}),
            "not image or binary",
        ),
        (
            "# X\n",
            "text/markdown",
            json!({"select":"X","view":"outline"}),
            "select cannot combine",
        ),
        (
            "# X\n",
            "text/markdown",
            json!({"view":"outline","byte_offset":0}),
            "requires select",
        ),
        (
            "# X\n",
            "text/markdown",
            json!({"select":"X","byte_limit":10}),
            "cannot combine",
        ),
        (
            "# X\n",
            "text/markdown",
            json!({"view":"outline","grep":"X"}),
            "cannot combine",
        ),
        (
            "# X\0\n",
            "text/markdown",
            json!({"view":"outline"}),
            "without NUL",
        ),
        (
            "# X\n",
            "text/markdown",
            json!({"select":"missing"}),
            "No section",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let url = media_url(&format!("{case:064x}"));
        put_media(&ctx.store, &url, source.as_bytes(), mime)
            .await
            .unwrap();
        let result = read(&ctx, &url, args).await;
        assert_error_contains(&result, expected);
    }
    put_media(&ctx.store, &url, b"{\"key\":", "application/json")
        .await
        .unwrap();
    let malformed = read(&ctx, &url, json!({"view":"outline"})).await;
    assert_eq!(fields(&malformed)["parse_complete"], false);
    let url = media_url(HASH_B);
    put_media(&ctx.store, &url, &[0xff], "text/plain")
        .await
        .unwrap();
    assert_error_contains(
        &read(&ctx, &url, json!({"view":"outline","language":"markdown"})).await,
        "UTF-8",
    );
    let url = media_url(&format!("{:064x}", 100));
    put_media(
        &ctx.store,
        &url,
        &vec![b'x'; harnx_structure::MAX_SOURCE_BYTES + 1],
        "text/plain",
    )
    .await
    .unwrap();
    let large = read(&ctx, &url, json!({"view":"outline","language":"markdown"})).await;
    assert_eq!(large["isError"], true);
}

#[tokio::test]
async fn rendered_plan_updates_invalidate_old_outline_ids() {
    let Some(ctx) = TestContext::start().await else {
        return;
    };
    let url = CidUrl::Plan {
        session: CoreSessionRef::new(Some("test-agent".into()), "abcDEF".into()).unwrap(),
        slug: "outline-plan".into(),
        item: PlanItem::Index,
    };
    let store = ensure_plans_bucket(&ctx.jetstream, 1).await.unwrap();
    let mut doc = PlanDocument {
        front: PlanFrontMatter {
            id: url.to_string(),
            title: Some("Plan".into()),
            created_at: "2026-01-01T00:00:00Z".into(),
            ..PlanFrontMatter::default()
        },
        body: "## Detail\nOriginal description\n".into(),
    };
    create_document(&store, &url, &serialize_plan(&doc).unwrap())
        .await
        .unwrap();
    let outline = read(&ctx, &url, json!({"view":"outline"})).await;
    let detail = fields(&outline)["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "Detail")
        .unwrap();
    let selected = read(&ctx, &url, json!({"select":detail["id"]})).await;
    assert!(fields(&selected)["text"]
        .as_str()
        .unwrap()
        .contains("Original description"));
    doc.body = "## Detail\nUpdated description\n".into();
    store
        .put(url.kv_key(), serialize_plan(&doc).unwrap().into())
        .await
        .unwrap();
    let stale = read(&ctx, &url, json!({"select":detail["id"]})).await;
    assert_error_contains(&stale, "Stale outline ID");
    let fresh = read(&ctx, &url, json!({"select":"Detail"})).await;
    assert!(fields(&fresh)["text"]
        .as_str()
        .unwrap()
        .contains("Updated description"));
}

#[tokio::test]
async fn mcp_hop_preserves_outline_schema_and_model_selection() {
    use rmcp::model::{CallToolRequestParams, RequestParamsMeta};
    use rmcp::ServiceExt;
    let Some(ctx) = TestContext::start().await else {
        return;
    };
    let url = media_url(HASH_A);
    put_media(
        &ctx.store,
        &url,
        b"{\"config\": {\"port\": 8080}}",
        "application/json",
    )
    .await
    .unwrap();
    let adapter = harnx_toolset_server::McpToolsetAdapter {
        toolset: std::sync::Arc::new(ctx.toolset.clone()),
    };
    let (client_io, server_io) = tokio::io::duplex(16 * 1024);
    let server_task = tokio::spawn(async move {
        let service = adapter.serve(server_io).await.unwrap();
        service.waiting().await.unwrap();
    });
    let client = ().serve(client_io).await.unwrap();
    let specs = client.list_tools(None).await.unwrap();
    let spec = specs
        .tools
        .iter()
        .find(|tool| tool.name == "attachment_read")
        .unwrap();
    for parameter in ["view", "select", "language", "max_depth"] {
        assert!(spec.input_schema["properties"].get(parameter).is_some());
    }
    let mut request = CallToolRequestParams::new("attachment_read").with_arguments(
        json!({"url":url.to_string(),"view":"outline"})
            .as_object()
            .unwrap()
            .clone(),
    );
    request
        .meta_mut()
        .get_or_insert_with(rmcp::model::RequestMetaObject::new)
        .insert("harnx:structured_result".into(), json!(true));
    let outline = client.call_tool(request).await.unwrap();
    let outline = outline.structured_content.unwrap();
    assert_eq!(outline["parse_complete"], true);
    let entry = outline["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["qualified"] == "/config/port")
        .unwrap();
    let selected = client
        .call_tool(
            CallToolRequestParams::new("attachment_read").with_arguments(
                json!({"url":url.to_string(),"select":entry["id"]})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await
        .unwrap();
    assert!(selected.structured_content.is_none());
    assert_eq!(
        selected.content[0].as_text().unwrap().text,
        "\"port\": 8080"
    );
    client.cancel().await.unwrap();
    server_task.await.unwrap();
}

#[tokio::test]
async fn invalid_options_are_rejected_before_resolving_a_missing_cid() {
    let Some(ctx) = TestContext::start().await else {
        return;
    };
    let missing = media_url(HASH_A);
    for (args, expected) in [
        (
            json!({"on_overflow":"outline","head_lines":1}),
            "cannot combine",
        ),
        (json!({"max_depth":1}), "requires view=outline or select"),
        (
            json!({"view":"outline", "max_output_bytes":0}),
            "must be positive",
        ),
        (json!({"view":"outline", "grep":"x"}), "cannot combine"),
        (
            json!({"view":"outline", "select":"anything"}),
            "select cannot combine",
        ),
        (
            json!({"select":"anything", "byte_offset":0, "offset":1}),
            "cannot combine offset",
        ),
    ] {
        assert_error_contains(&read(&ctx, &missing, args).await, expected);
    }
}
