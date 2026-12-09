//! `get_plan`, `get_task` and `get_note` stay within the result cap, and the
//! hint they give reads the whole document back through `attachment_read`.

use super::{cid_from, text, TestContext};
use harnx_core::cid_url::CidUrl;
use harnx_toolset::{ToolInvocation, ToolInvocationContext, Toolset, CAPABILITY_STRUCTURED_RESULT};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

const MAX_RESULT_BYTES: usize = 131_072;

/// A Markdown body of about 280 KB in 400 sections.
fn large_body() -> String {
    (0..400)
        .map(|n| {
            format!(
                "## Section {n:03}\n\n{}\n\n",
                format!("line {n} ").repeat(80)
            )
        })
        .collect()
}

#[tokio::test]
async fn nats_oversized_documents_preview_and_read_back_from_their_urls() {
    let Some(context) = TestContext::start().await else {
        return;
    };
    let body = large_body();
    let plan = cid_from(
        &context
            .invoke(
                "add_plan",
                json!({"name": "Large", "content": body}),
                Some(context.caller.clone()),
            )
            .await,
    );
    let task = cid_from(
        &context
            .invoke(
                "add_task",
                json!({"plan": plan, "title": "Big", "body": body}),
                None,
            )
            .await,
    );
    let note = cid_from(
        &context
            .invoke(
                "add_note",
                json!({"plan": plan, "id": "big", "body": body}),
                None,
            )
            .await,
    );
    for (tool, url, args) in [
        ("get_plan", &plan, json!({"plan": plan})),
        ("get_task", &task, json!({"plan": plan, "id": task})),
        ("get_note", &note, json!({"plan": plan, "note_id": "big"})),
    ] {
        for scripted in [false, true] {
            let result = invoke(&context, tool, args.clone(), scripted).await;
            let size = serde_json::to_vec(&result).unwrap().len();
            assert!(size <= MAX_RESULT_BYTES, "{tool}: {size} bytes");
            assert_eq!(result["isError"], false, "{tool}");
            assert!(result.get("structuredContent").is_none(), "{tool}");
            let preview = text(&result);
            assert!(
                preview.contains("exceeded the 131072-byte result limit"),
                "{tool}: {preview:.400}"
            );
            assert!(
                preview.contains(&format!("Original: {url}. ")),
                "{tool}: {preview:.400}"
            );
            assert!(preview.contains("view=outline"), "{tool}: {preview:.400}");
            assert_reads_back(&context, url, preview).await;
        }
    }
}

async fn invoke(context: &TestContext, tool: &str, args: Value, scripted: bool) -> Value {
    let capabilities = match scripted {
        true => [CAPABILITY_STRUCTURED_RESULT.to_string()].into(),
        false => Default::default(),
    };
    context
        .toolset
        .invoke_with_context(ToolInvocation {
            tool: tool.to_string(),
            args,
            context: ToolInvocationContext {
                capabilities,
                ..Default::default()
            },
            cancel: CancellationToken::new(),
        })
        .await
        .expect("read result")
}

/// The preview's outline row for "Section 017" selects exactly that section
/// of the Markdown the URL renders.
async fn assert_reads_back(context: &TestContext, url: &str, preview: &str) {
    let rendered =
        harnx_blob_store::plans::render(&context.jetstream, &CidUrl::parse(url).unwrap())
            .await
            .expect("render")
            .markdown;
    let row = preview
        .lines()
        .find(|line| line.contains("Section 017"))
        .unwrap_or_else(|| panic!("no outline row for Section 017 in {preview:.2000}"));
    let id = row.split_whitespace().next().expect("row ID").to_owned();
    let expected = &rendered[section_range(&rendered, "## Section 017", "## Section 018")];
    let selected = read(context, json!({"url": url, "select": id})).await;
    assert_eq!(selected, expected, "{url} select {id}");
    let outline = read(context, json!({"url": url, "view": "outline"})).await;
    assert!(outline.contains("Section 017"), "{outline:.2000}");
}

fn section_range(text: &str, start: &str, end: &str) -> std::ops::Range<usize> {
    let from = text.find(start).expect("section start");
    let to = text.find(end).expect("section end");
    from..to
}

async fn read(context: &TestContext, args: Value) -> String {
    let params = serde_json::from_value(args).expect("attachment_read params");
    let result = harnx_attachment_tools::handlers::attachment_read(
        &context.jetstream,
        params,
        harnx_attachment_tools::ResultStyle::Script,
    )
    .await
    .expect("attachment_read");
    let value = serde_json::to_value(result).unwrap();
    value["structuredContent"]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("text in {value:.2000}"))
        .to_owned()
}
