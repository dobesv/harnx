use super::*;

mod strict;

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
    let url = media_url(&strict_fixture_hash(0x54));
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

#[tokio::test]
async fn explicit_error_honors_native_script_selection_and_exact_budget() {
    let Some(ctx) = TestContext::start().await else {
        panic!("NATS required for strict overflow regression")
    };
    let url = media_url(&strict_fixture_hash(0x55));
    put_media(&ctx.store, &url, b"abc\ndef\nghi\n", "text/plain")
        .await
        .unwrap();
    for structured in [false, true] {
        for (cap, failed) in [(4, false), (3, true)] {
            let args = json!({"url":url.to_string(),"on_overflow":"error","offset":2,"limit":1,"max_output_bytes":cap});
            let result = if structured {
                ctx.invoke_structured("attachment_read", args, None).await
            } else {
                ctx.invoke("attachment_read", args, None).await
            };
            assert_eq!(
                result["isError"].as_bool().unwrap_or(false),
                failed,
                "{result}"
            );
            if failed {
                assert!(
                    first_text(&result).contains("effective budget="),
                    "{result}"
                );
            }
        }
        let args = json!({"url":url.to_string(),"on_overflow":"error","head_lines":0,"tail_lines":0,"max_output_bytes":1});
        let empty = if structured {
            ctx.invoke_structured("attachment_read", args, None).await
        } else {
            ctx.invoke("attachment_read", args, None).await
        };
        assert_ne!(empty["isError"], true, "{empty}");
    }
    let url = media_url(&strict_fixture_hash(0x56));
    put_media(
        &ctx.store,
        &url,
        b"{\"target\":\"abcdefgh\"}",
        "application/json",
    )
    .await
    .unwrap();
    for extra in [json!({"select":"/target"}), json!({"view":"outline"})] {
        let mut args = json!({"url":url.to_string(),"on_overflow":"error","max_output_bytes":1});
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let failed = ctx.invoke_structured("attachment_read", args, None).await;
        assert_eq!(failed["isError"], true, "{failed}");
    }
}

fn strict_fixture_hash(value: u64) -> String {
    format!("{value:064x}")
}

#[tokio::test]
async fn strict_error_refuses_automatic_outline_instead_of_source() {
    let ctx = TestContext::start()
        .await
        .expect("NATS required for strict overflow regression");
    let url = media_url(&strict_fixture_hash(0x57));
    let source = json!({"data":"x".repeat(20_000),"target":42}).to_string();
    let cap = 4096;
    assert!(source.len() > cap);
    put_media(&ctx.store, &url, source.as_bytes(), "application/json")
        .await
        .unwrap();
    let preview = ctx
        .invoke(
            "attachment_read",
            json!({"url":url.to_string(),"max_output_bytes":cap}),
            None,
        )
        .await;
    assert_ne!(preview["isError"], true, "{preview}");
    assert!(
        first_text(&preview).contains("table of contents"),
        "{preview}"
    );
    assert!(serde_json::to_vec(&preview).unwrap().len() <= cap);
    let strict = ctx
        .invoke(
            "attachment_read",
            json!({"url":url.to_string(),"on_overflow":"error","max_output_bytes":cap}),
            None,
        )
        .await;
    assert_error_contains(&strict, "selected attachment text exceeds byte budget");
}

#[tokio::test]
async fn strict_error_checks_serialized_image_envelope() {
    let ctx = TestContext::start()
        .await
        .expect("NATS required for strict overflow regression");
    let url = media_url(&strict_fixture_hash(0x58));
    let png = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=").unwrap();
    put_media(&ctx.store, &url, &png, "image/png")
        .await
        .unwrap();
    let full = ctx
        .invoke(
            "attachment_read",
            json!({"url":url.to_string(),"on_overflow":"error"}),
            None,
        )
        .await;
    assert_ne!(full["isError"], true, "{full}");
    assert_eq!(full["content"][0]["type"], "image");
    let cap = serde_json::to_vec(&full).unwrap().len();
    assert!(cap > png.len());
    let fit = ctx
        .invoke(
            "attachment_read",
            json!({"url":url.to_string(),"on_overflow":"error","max_output_bytes":cap}),
            None,
        )
        .await;
    assert_ne!(fit["isError"], true, "{fit}");
    let failed = ctx
        .invoke(
            "attachment_read",
            json!({"url":url.to_string(),"on_overflow":"error","max_output_bytes":cap - 1}),
            None,
        )
        .await;
    assert_error_contains(&failed, "image response exceeds byte budget");
}

#[tokio::test]
async fn strict_error_honors_zero_line_budget_without_raising_it() {
    let ctx = TestContext::start()
        .await
        .expect("NATS required for strict overflow regression");
    let url = media_url(&strict_fixture_hash(0x59));
    put_media(&ctx.store, &url, b"\n", "text/plain")
        .await
        .unwrap();
    for structured in [false, true] {
        let args = json!({"url":url.to_string(),"on_overflow":"error","max_output_bytes":0});
        let failed = if structured {
            ctx.invoke_structured("attachment_read", args, None).await
        } else {
            ctx.invoke("attachment_read", args, None).await
        };
        assert_error_contains(&failed, "effective budget=0 bytes");
        let args = json!({"url":url.to_string(),"on_overflow":"error","max_output_bytes":0,"head_lines":0,"tail_lines":0});
        let empty = if structured {
            ctx.invoke_structured("attachment_read", args, None).await
        } else {
            ctx.invoke("attachment_read", args, None).await
        };
        assert_ne!(empty["isError"], true, "{empty}");
        let text = if structured {
            empty["structuredContent"]["text"].as_str().unwrap()
        } else {
            first_text(&empty)
        };
        assert_eq!(text, "");
    }
}

#[tokio::test]
async fn strict_error_byte_window_requires_complete_selected_page() {
    let ctx = TestContext::start()
        .await
        .expect("NATS required for strict overflow regression");
    let url = media_url(&strict_fixture_hash(0x60));
    put_media(&ctx.store, &url, b"abc\ndef\nghi\n", "text/plain")
        .await
        .unwrap();
    for structured in [false, true] {
        let args = json!({"url":url.to_string(),"on_overflow":"error","byte_offset":4,"byte_limit":4,"max_output_bytes":4});
        let fit = if structured {
            ctx.invoke_structured("attachment_read", args, None).await
        } else {
            ctx.invoke("attachment_read", args, None).await
        };
        assert_ne!(fit["isError"], true, "{fit}");
        let text = if structured {
            fit["structuredContent"]["text"].as_str().unwrap()
        } else {
            first_text(&fit)
        };
        assert_eq!(text, "def\n");
        let args = json!({"url":url.to_string(),"on_overflow":"error","byte_offset":4,"byte_limit":4,"max_output_bytes":3});
        let failed = if structured {
            ctx.invoke_structured("attachment_read", args, None).await
        } else {
            ctx.invoke("attachment_read", args, None).await
        };
        assert_error_contains(
            &failed,
            "requested attachment byte window exceeds byte budget",
        );
    }
}
