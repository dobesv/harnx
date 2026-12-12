use super::*;

async fn read(ctx: &TestContext, args: Value, structured: bool) -> Value {
    if structured {
        ctx.invoke_structured("attachment_read", args, None).await
    } else {
        ctx.invoke("attachment_read", args, None).await
    }
}

fn selected_text(result: &Value, structured: bool) -> &str {
    assert_ne!(result["isError"], true, "{result}");
    if structured {
        result["structuredContent"]["text"].as_str().unwrap()
    } else {
        first_text(result)
    }
}

#[tokio::test]
async fn strict_grep_selects_matching_lines_in_both_styles() {
    let ctx = TestContext::start()
        .await
        .expect("NATS required for strict grep regression");
    let url = media_url(&strict_fixture_hash(0x61));
    put_media(
        &ctx.store,
        &url,
        b"skip\r\nkeep two\r\nskip\nkeep four\nlast",
        "text/plain",
    )
    .await
    .unwrap();
    for structured in [false, true] {
        let args = json!({"url":url.to_string(),"on_overflow":"error","grep":"^keep (two|four)$","max_output_bytes":65536});
        let result = read(&ctx, args, structured).await;
        assert_eq!(
            selected_text(&result, structured),
            "keep two\r\nkeep four\n"
        );
        let args = json!({"url":url.to_string(),"on_overflow":"error","grep":"absent","max_output_bytes":65536});
        let zero = read(&ctx, args, structured).await;
        assert_eq!(selected_text(&zero, structured), "");
    }
}

#[tokio::test]
async fn strict_grep_rejects_invalid_pattern_in_both_styles() {
    let ctx = TestContext::start()
        .await
        .expect("NATS required for strict grep regression");
    let url = media_url(&strict_fixture_hash(0x62));
    put_media(&ctx.store, &url, b"valid text\n", "text/plain")
        .await
        .unwrap();
    for structured in [false, true] {
        let args = json!({"url":url.to_string(),"on_overflow":"error","grep":"[","max_output_bytes":65536});
        let result = read(&ctx, args, structured).await;
        assert_error_contains(&result, "invalid grep regex:");
        assert!(result.get("structuredContent").is_none());
    }
}

#[tokio::test]
async fn strict_grep_rejects_evaluation_failure_in_both_styles() {
    let ctx = TestContext::start()
        .await
        .expect("NATS required for strict grep regression");
    let url = media_url(&strict_fixture_hash(0x63));
    // The literal b is present, but the final c forces backtracking to exhaust its limit.
    let source = format!("{}bc\n", "a".repeat(64));
    let pattern = r"^(a|aa)+(?=b)b$";
    assert!(fancy_regex::Regex::new(pattern)
        .unwrap()
        .is_match(source.trim_end())
        .is_err());
    put_media(&ctx.store, &url, source.as_bytes(), "text/plain")
        .await
        .unwrap();
    for structured in [false, true] {
        let args = json!({"url":url.to_string(),"on_overflow":"error","grep":pattern,"max_output_bytes":65536});
        let result = read(&ctx, args, structured).await;
        assert_error_contains(&result, "grep evaluation failed:");
        assert!(result.get("structuredContent").is_none());
    }
}

#[tokio::test]
async fn strict_implicit_byte_page_rejects_hidden_remainder_in_both_styles() {
    let ctx = TestContext::start()
        .await
        .expect("NATS required for strict byte regression");
    let url = media_url(&strict_fixture_hash(0x64));
    let page_bytes = 131_072;
    let source = format!("{}remaining", "x".repeat(page_bytes));
    put_media(&ctx.store, &url, source.as_bytes(), "text/plain")
        .await
        .unwrap();
    for structured in [false, true] {
        // Output budget fits the whole source: only the implicit byte-page cut may reject it.
        let args = json!({"url":url.to_string(),"on_overflow":"error","byte_offset":0,"max_output_bytes":source.len()});
        let failed = read(&ctx, args.clone(), structured).await;
        assert_error_contains(
            &failed,
            "default byte-page limit; set byte_limit explicitly",
        );
        let mut explicit = args.clone();
        explicit["byte_limit"] = page_bytes.into();
        let page = read(&ctx, explicit, structured).await;
        assert_eq!(selected_text(&page, structured), &source[..page_bytes]);
        if structured {
            assert_eq!(page["structuredContent"]["next_byte_offset"], page_bytes);
            assert_eq!(page["structuredContent"]["end_of_content"], false);
        }
        let mut full = args;
        full["byte_limit"] = source.len().into();
        let result = read(&ctx, full, structured).await;
        assert_eq!(selected_text(&result, structured), source);
        // Omitting byte_limit is valid when exactly one default page remains.
        let fit = read(&ctx, json!({"url":url.to_string(),"on_overflow":"error","byte_offset":source.len() - page_bytes,"max_output_bytes":source.len()}), structured).await;
        assert_eq!(
            selected_text(&fit, structured),
            &source[source.len() - page_bytes..]
        );
    }
}
