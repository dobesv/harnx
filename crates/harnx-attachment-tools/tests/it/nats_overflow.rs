use super::*;

#[tokio::test]
async fn automatic_attachment_outline_is_bounded_and_original_is_retrievable() {
    let Some(ctx) = TestContext::start().await else {
        return;
    };
    for (i, mime, source, selector, expected) in [
        (
            1,
            "application/json",
            json!({"first":"x".repeat(30_000),"target":42}).to_string(),
            "/target",
            "\"target\":42",
        ),
        (
            2,
            "application/yaml",
            format!("first: {}\ntarget: 42 # original\n", "x".repeat(30_000)),
            "/0/target",
            "target: 42 # original\n",
        ),
        (
            3,
            "text/markdown",
            format!("# First\n{}\n## Target\noriginal\n", "x".repeat(30_000)),
            "First > Target",
            "## Target\noriginal\n",
        ),
        (
            4,
            "application/typescript",
            format!(
                "function first() {{ /*{}*/ }}\nfunction target() {{ return 42; }}\n",
                "x".repeat(30_000)
            ),
            "target",
            "function target() { return 42; }\n",
        ),
    ] {
        let url = media_url(&format!("{i:064x}"));
        put_media(&ctx.store, &url, source.as_bytes(), mime)
            .await
            .unwrap();
        let args = json!({"url":url.to_string(),"max_output_bytes":4096});
        let result = ctx.invoke("attachment_read", args.clone(), None).await;
        assert!(
            first_text(&result).contains("table of contents"),
            "{result}"
        );
        assert!(serde_json::to_vec(&result).unwrap().len() <= 4096);
        let selected = ctx
            .invoke_structured(
                "attachment_read",
                json!({"url":url.to_string(),"select":selector}),
                None,
            )
            .await;
        assert_eq!(
            selected["structuredContent"]["text"], expected,
            "{selected}"
        );
        for extra in [
            json!({"on_overflow":"head_tail"}),
            json!({"offset":1}),
            json!({"limit":1}),
            json!({"head_lines":1}),
            json!({"byte_offset":0,"byte_limit":4096}),
        ] {
            let mut filtered = args.clone();
            filtered
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            let result = ctx.invoke("attachment_read", filtered, None).await;
            assert!(
                !first_text(&result).contains("table of contents"),
                "{result}"
            );
        }
        let script = ctx.invoke_structured("attachment_read", args, None).await;
        assert!(!first_text(&script).contains("table of contents"));
    }
}

/// Parse `ID kind "path" [lines a:b; bytes s:e] signature` preview rows.
fn preview_rows(text: &str) -> Vec<(String, String, String)> {
    text.lines()
        .filter_map(|line| {
            let (id, rest) = line.split_once(' ')?;
            let (kind, rest) = rest.split_once(' ')?;
            if !id.contains(':') || !rest.starts_with('"') {
                return None;
            }
            let end = rest.find("\" [lines ")?;
            let path: String = serde_json::from_str(&rest[..=end]).ok()?;
            Some((id.to_string(), kind.to_string(), path))
        })
        .collect()
}

#[tokio::test]
async fn d1_preview_ids_and_paths_round_trip_through_attachment_read() {
    let Some(ctx) = TestContext::start().await else {
        return;
    };
    let pad = "x".repeat(20_000);
    for (i, mime, source, path_suffix, expected) in [
        (
            0x51,
            "text/markdown",
            format!("# Report\n{pad}\n\n```json\n{{\"target\": 42}}\n```\n"),
            "code[1]#/target",
            "\"target\": 42",
        ),
        (
            0x52,
            "application/x-ndjson",
            format!("{{\"pad\":\"{pad}\"}}\n{{\"n\":1}}\n{{\"target\":42}}\n"),
            "/2",
            "{\"target\":42}",
        ),
        (
            0x53,
            "text/plain",
            format!("[INFO] starting\n{pad}\n{{\"target\": [1, 2]}}\n[INFO] done\n"),
            "/target",
            "\"target\": [1, 2]",
        ),
    ] {
        let url = media_url(&format!("{i:064x}"));
        put_media(&ctx.store, &url, source.as_bytes(), mime)
            .await
            .unwrap();
        let result = ctx
            .invoke(
                "attachment_read",
                json!({"url":url.to_string(),"max_output_bytes":4096}),
                None,
            )
            .await;
        let text = first_text(&result);
        assert!(text.contains("table of contents"), "{mime}: {result}");
        assert!(serde_json::to_vec(&result).unwrap().len() <= 4096);
        let rows = preview_rows(text);
        if mime == "text/plain" {
            // Log prefixes stay prose; only the line-start JSON value is data.
            assert!(
                rows.iter()
                    .filter(|(_, kind, _)| kind != "text")
                    .all(|(_, _, path)| !path.contains("INFO")),
                "{text}"
            );
        }
        let (id, _, path) = rows
            .iter()
            .find(|(_, _, path)| path.ends_with(path_suffix))
            .unwrap_or_else(|| panic!("{mime}: no {path_suffix} row in {text}"))
            .clone();
        for selector in [id, path] {
            let selected = ctx
                .invoke_structured(
                    "attachment_read",
                    json!({"url":url.to_string(),"select":selector}),
                    None,
                )
                .await;
            assert_eq!(
                selected["structuredContent"]["text"], expected,
                "{mime} {selector}: {selected}"
            );
        }
    }
}

#[tokio::test]
async fn stored_ndjson_supports_grep_and_line_ranges() {
    let Some(ctx) = TestContext::start().await else {
        return;
    };
    let source = "{\"n\":1}\n{\"n\":2,\"target\":true}\n{\"n\":3}\n";
    let url = media_url(&format!("{:064x}", 0x54));
    put_media(&ctx.store, &url, source.as_bytes(), "application/x-ndjson")
        .await
        .unwrap();
    let grep = ctx
        .invoke_structured(
            "attachment_read",
            json!({"url":url.to_string(),"grep":"target"}),
            None,
        )
        .await;
    let text = grep["structuredContent"]["text"]
        .as_str()
        .unwrap_or_default();
    assert!(
        text.contains("\"target\":true") && !text.contains("\"n\":3"),
        "{grep}"
    );
    let range = ctx
        .invoke_structured(
            "attachment_read",
            json!({"url":url.to_string(),"offset":3,"limit":1}),
            None,
        )
        .await;
    let text = range["structuredContent"]["text"]
        .as_str()
        .unwrap_or_default();
    assert!(
        text.contains("{\"n\":3}") && !text.contains("target"),
        "{range}"
    );
}
