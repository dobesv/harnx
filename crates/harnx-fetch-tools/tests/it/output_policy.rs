mod window;

// Model calls go through the output policy: the
// whole presented text (for `fetch_json`, the untruncated pretty JSON) is
// the retained original, and the reply is a bounded preview naming it.

use harnx_attachment_tools::{handlers::attachment_read, ResultStyle};
use harnx_fetch_tools::FetchToolset;
use harnx_toolset::{SessionRef, ToolInvocation, ToolInvocationContext, Toolset as _};
use harnx_toolset_server::output_policy::OutputPolicies;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// The default policy cap, equal to today's default output budget.
const CAP: usize = 131_072;

/// About 2 MB of compact JSON: 24,000 small records, 144,000 values in all.
/// The outline indexes only its first 10,000 entries; later records have no
/// row but still select by JSON Pointer. Pretty-printed, the retained
/// original stays under the 4 MiB structural-read limit.
fn big_json() -> Value {
    let items: Vec<Value> = (0..24_000)
        .map(|id| {
            json!({
                "id": id,
                "name": format!("item-{id:05}"),
                "sku": format!("SKU-{id:05}-XL"),
                "category": "hardware",
                "price": 19.99,
            })
        })
        .collect();
    json!({"items": items})
}

async fn serve(route: &str, body: String, mime: &str) -> MockServer {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(route))
        .respond_with(ResponseTemplate::new(200).set_body_raw(body, mime))
        .mount(&mock)
        .await;
    mock
}

fn session() -> SessionRef {
    SessionRef {
        agent: Some("pantheon/tester".into()),
        session_id: "fetchpol1".into(),
    }
}

async fn call(
    toolset: &FetchToolset,
    tool: &str,
    args: Value,
    session: Option<SessionRef>,
) -> Value {
    toolset
        .invoke_with_context(ToolInvocation {
            tool: tool.to_owned(),
            args,
            context: ToolInvocationContext {
                invoking_session: session,
                ..Default::default()
            },
            cancel: CancellationToken::new(),
        })
        .await
        .unwrap()
}

/// The preview's text, after checking the bounds every caller gets.
fn preview_text(result: &Value, cap: usize) -> &str {
    assert_eq!(result["isError"], json!(false));
    assert!(result.get("structuredContent").is_none());
    assert!(serde_json::to_vec(result).unwrap().len() <= cap);
    let content = result["content"].as_array().expect("content");
    assert_eq!(content.len(), 1);
    content[0]["text"].as_str().expect("text block")
}

fn cid_in(text: &str) -> &str {
    text.split_whitespace()
        .find(|word| word.starts_with("cid:media:"))
        .unwrap_or_else(|| panic!("retained original named: {}", &text[..text.len().min(400)]))
        .trim_end_matches(['.', ',', ')', ']', ';'])
}

async fn read(js: &async_nats::jetstream::Context, args: Value) -> String {
    let read = attachment_read(
        js,
        serde_json::from_value(args).unwrap(),
        ResultStyle::Script,
    )
    .await
    .expect("attachment_read");
    let read = serde_json::to_value(read).unwrap();
    read["structuredContent"]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("text read: {}", &read.to_string()[..300]))
        .to_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oversized_json_is_outlined_retained_and_selectable() {
    harnx_core::require_nextest();
    // This checks what the outline holds, not how fast it is built, and a
    // loaded machine can need more than the default budget for 3 MB.
    harnx_structure::set_parse_budget_for_tests(std::time::Duration::from_secs(120));
    let broker = harnx_test_bins::spawn_nats_server()
        .await
        .unwrap()
        .expect("nats-server binary required (NATS_SERVER_BIN or PATH)");
    let client = async_nats::connect(broker.url()).await.unwrap();
    let js = async_nats::jetstream::new(client);
    let body = big_json();
    let raw = body.to_string();
    assert!(raw.len() > 2_000_000, "{}", raw.len());
    let mock = serve("/big.json", raw, "application/json").await;
    let toolset = FetchToolset::with_allow_private_ip(true).with_result_storage(js.clone(), 1);

    let url = format!("{}/big.json", mock.uri());
    let result = call(&toolset, "fetch_json", json!({"url": url}), Some(session())).await;
    let text = preview_text(&result, CAP);
    assert!(
        text.contains("\"items\": array[24000]"),
        "{}",
        &text[..text.len().min(600)]
    );
    assert!(!text.contains("[JSON preview"), "no window prefix");
    let cid = cid_in(text).to_owned();

    // The stored original is the whole pretty JSON, with no preview prefix.
    let pretty = serde_json::to_string_pretty(&body).unwrap();
    const PAGE: usize = 1024 * 1024;
    for offset in (0..pretty.len()).step_by(PAGE) {
        let args = json!({"url": cid, "byte_offset": offset, "byte_limit": PAGE});
        let end = (offset + PAGE).min(pretty.len());
        assert_eq!(
            read(&js, args).await,
            pretty[offset..end],
            "page at {offset}"
        );
    }

    // Structural reads accept sources up to 4 MiB.
    assert!(pretty.len() < 4 * 1024 * 1024, "{}", pretty.len());
    // Record 1234 has an outline row; 23456 lies past the entry budget.
    for n in [1234, 23_456] {
        let selector = format!("/items/{n}");
        let selected = read(&js, json!({"url": cid, "select": selector})).await;
        assert_eq!(
            serde_json::from_str::<Value>(&selected).unwrap(),
            body["items"][n]
        );
    }
    let name = read(&js, json!({"url": cid, "select": "/items/23456/name"})).await;
    assert_eq!(name, "\"name\": \"item-23456\"");
}

#[tokio::test]
async fn without_a_session_the_preview_stays_within_todays_bounds() {
    harnx_core::require_nextest();
    let mock = serve("/big.json", big_json().to_string(), "application/json").await;
    let toolset = FetchToolset::with_allow_private_ip(true);
    let url = format!("{}/big.json", mock.uri());
    for session in [None, Some(session())] {
        // A session without storage can't retain either.
        let result = call(&toolset, "fetch_json", json!({"url": url}), session).await;
        let text = preview_text(&result, CAP);
        assert!(text.contains("original not retained"), "{}", &text[..300]);
        assert!(!text.contains("cid:"));
    }
}

#[tokio::test]
async fn large_markdown_gets_a_bounded_preview() {
    harnx_core::require_nextest();
    let html: String = (0..5_000)
        .map(|n| format!("<h2>Section {n}</h2>\n<p>Paragraph {n} with words.</p>\n"))
        .collect();
    let mock = serve("/page.html", html, "text/html").await;
    let toolset = FetchToolset::with_allow_private_ip(true);
    let url = format!("{}/page.html", mock.uri());
    let result = call(&toolset, "fetch_markdown", json!({"url": url}), None).await;
    let text = preview_text(&result, CAP);
    assert!(text.starts_with("[Result exceeded"), "{}", &text[..200]);
}

#[tokio::test]
async fn fitting_results_are_the_whole_presented_text() {
    harnx_core::require_nextest();
    let body = json!({"items": [1, 2, 3], "name": "small"});
    let mock = serve("/small.json", body.to_string(), "application/json").await;
    let toolset = FetchToolset::with_allow_private_ip(true);
    let url = format!("{}/small.json", mock.uri());
    let result = call(&toolset, "fetch_json", json!({"url": url}), Some(session())).await;
    assert_eq!(result["isError"], json!(false));
    assert_eq!(
        result["content"],
        json!([{"type": "text", "text": serde_json::to_string_pretty(&body).unwrap()}])
    );
}

#[tokio::test]
async fn per_tool_caps_apply() {
    harnx_core::require_nextest();
    let body: Vec<Value> = (0..400).map(|id| json!({"id": id})).collect();
    let mock = serve("/list.json", json!(body).to_string(), "application/json").await;
    let policies = OutputPolicies::builder()
        .tool_override("fetch_json=max_bytes:2048".parse().unwrap())
        .build()
        .unwrap();
    let toolset = FetchToolset::with_allow_private_ip(true).with_output_policies(policies);
    let url = format!("{}/list.json", mock.uri());
    let result = call(&toolset, "fetch_json", json!({"url": url}), None).await;
    let text = preview_text(&result, 2048);
    assert!(
        text.starts_with("[Result exceeded the 2048-byte result limit"),
        "{}",
        &text[..200]
    );
}
