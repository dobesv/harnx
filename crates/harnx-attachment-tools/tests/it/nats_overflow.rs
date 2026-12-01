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
