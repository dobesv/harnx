//! Overflow previews and selection for data past the 10k-entry outline budget.
use super::*;

/// One ~130-byte user record with six fields.
fn user(i: usize) -> String {
    json!({
        "id": i,
        "name": format!("user-{i}"),
        "email": format!("user{i}@example.com"),
        "active": !i.is_multiple_of(3),
        "score": (i % 97) as f64 + 0.5,
        "team": format!("team-{:03}-platform-engineering", i % 211),
    })
    .to_string()
}

/// These tests check what the outline of a large source holds, not how fast it
/// is built, and a loaded machine can need more than the default budget.
fn allow_slow_parsing() {
    harnx_core::require_nextest();
    harnx_structure::set_parse_budget_for_tests(std::time::Duration::from_secs(120));
}

async fn put(ctx: &TestContext, n: u64, source: &str, mime: &str) -> String {
    let url = media_url(&format!("{n:064x}"));
    put_media(&ctx.store, &url, source.as_bytes(), mime)
        .await
        .unwrap();
    url.to_string()
}

async fn select_text(ctx: &TestContext, url: &str, selector: &str) -> Value {
    let selected = ctx
        .invoke_structured(
            "attachment_read",
            json!({"url":url,"select":selector}),
            None,
        )
        .await;
    selected["structuredContent"]["text"].clone()
}

/// The ID on the preview or outline row whose path is `path`.
fn row_id(text: &str, path: &str) -> String {
    let quoted = serde_json::to_string(path).unwrap();
    let needle = format!(" {quoted} [");
    let line = text
        .lines()
        .find(|line| line.contains(&needle))
        .unwrap_or_else(|| panic!("no {path} row in {text}"));
    line.split_once(' ').unwrap().0.to_string()
}

#[tokio::test]
async fn large_json_array_previews_and_selects_records_past_the_entry_budget() {
    allow_slow_parsing();
    let Some(ctx) = TestContext::start().await else {
        return;
    };
    let records: Vec<String> = (0..4800).map(user).collect();
    let source = format!("[\n{}\n]\n", records.join(",\n"));
    assert!(
        (550_000..700_000).contains(&source.len()),
        "{}",
        source.len()
    );
    let url = put(&ctx, 0x61, &source, "application/json").await;

    for budget in [4096, 16_384] {
        let result = ctx
            .invoke(
                "attachment_read",
                json!({"url":url,"max_output_bytes":budget}),
                None,
            )
            .await;
        assert!(serde_json::to_vec(&result).unwrap().len() <= budget);
        let text = first_text(&result);
        assert!(text.contains("table of contents"), "{result}");
        assert!(text.contains("array[4800] "), "{text}");
        assert!(text.contains("KiB"), "{text}");
        assert!(text.contains("select"), "{text}");
        // Preview rows carry the same IDs as the outline.
        let preview_id = row_id(text, "/0");
        assert_eq!(select_text(&ctx, &url, &preview_id).await, records[0]);
    }
    let outline = ctx
        .invoke_structured(
            "attachment_read",
            json!({"url":url,"view":"outline","max_depth":2,"limit":40}),
            None,
        )
        .await;
    let outline = outline["structuredContent"]["text"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(outline.contains("array[4800] "), "{outline}");
    let id = row_id(&outline, "/17");

    for selector in [id.as_str(), "/17"] {
        assert_eq!(
            select_text(&ctx, &url, selector).await,
            records[17],
            "{selector}"
        );
    }
    // Records and fields with no outline row resolve from the source bytes.
    assert_eq!(select_text(&ctx, &url, "/4799").await, records[4799]);
    assert_eq!(
        select_text(&ctx, &url, "/4700/name").await,
        "\"name\":\"user-4700\""
    );
    let missing = ctx
        .invoke("attachment_read", json!({"url":url,"select":"/4800"}), None)
        .await;
    assert!(first_text(&missing).contains("No section"), "{missing}");

    // IDs are bound to content: the same ordinal on other bytes is stale.
    let other = put(
        &ctx,
        0x62,
        &source.replace("user-17\"", "user-x\""),
        "application/json",
    )
    .await;
    let stale = ctx
        .invoke("attachment_read", json!({"url":other,"select":id}), None)
        .await;
    assert!(first_text(&stale).contains("Stale outline ID"), "{stale}");
}

#[tokio::test]
async fn large_ndjson_stream_outlines_and_selects_every_record() {
    allow_slow_parsing();
    let Some(ctx) = TestContext::start().await else {
        return;
    };
    let records: Vec<String> = (0..12_500).map(user).collect();
    let source = records.join("\n") + "\n";
    let url = put(&ctx, 0x63, &source, "application/x-ndjson").await;

    let result = ctx
        .invoke(
            "attachment_read",
            json!({"url":url,"max_output_bytes":4096}),
            None,
        )
        .await;
    assert!(serde_json::to_vec(&result).unwrap().len() <= 4096);
    let text = first_text(&result);
    assert!(text.contains("NDJSON records[12500] "), "{result}");

    let outline = ctx
        .invoke_structured("attachment_read", json!({"url":url,"view":"outline"}), None)
        .await;
    let outline = outline["structuredContent"]["text"]
        .as_str()
        .unwrap()
        .to_string();
    let id = row_id(&outline, "/3");
    assert_eq!(select_text(&ctx, &url, &id).await, records[3]);
    for n in [0, 9_999, 10_000, 12_499] {
        assert_eq!(select_text(&ctx, &url, &format!("/{n}")).await, records[n]);
    }
    assert_eq!(
        select_text(&ctx, &url, "/12000/email").await,
        "\"email\":\"user12000@example.com\""
    );
}
