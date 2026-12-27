//! Output policy on dispatched results: replies that fit every caller
//! projection pass through unchanged; larger ones (up to the 256 KiB download
//! ceiling) become a bounded text-only preview whose original, the pretty JSON
//! of the sanitized envelope, is retained for the invoking session and
//! readable with `attachment_read`.

use std::sync::Arc;

use harnx_attachment_tools::{handlers::attachment_read, ResultStyle};
use harnx_openapi_tools::dispatch::{DispatchConfig, Dispatcher};
use harnx_openapi_tools::{Catalog, SpecDocument};
use harnx_toolset::{
    SessionRef, ToolInvocation, ToolInvocationContext, ToolInvokeError, Toolset as _,
};
use harnx_toolset_server::output_policy::OutputPolicies;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use crate::dispatch_recorder::{MockRecorder, PlannedResponse};

const TOKEN: &str = "tok-policy-7c1e";
/// The default policy cap after clamping to the inline reply limit.
const CAP: usize = 122_880;

fn catalog() -> Catalog {
    let doc = SpecDocument::from_value(json!({
        "openapi": "3.0.3",
        "info": {"title": "Policy Test API", "version": "1.0.0"},
        "paths": {"/items": {"get": {
            "operationId": "listItems",
            "responses": {"200": {"description": "ok"}}
        }}}
    }))
    .unwrap();
    Catalog::build(&doc, "policyapi").unwrap()
}

async fn mock() -> MockRecorder {
    MockRecorder::spawn_http(Arc::new(|_| {
        PlannedResponse::json("200 OK", vec![], r#"{"ok":true}"#)
    }))
    .await
}

fn config(api: &MockRecorder, policies: OutputPolicies) -> DispatchConfig {
    let mut config = DispatchConfig {
        base_url: Some(api.url("/api")),
        bearer_token: Some(TOKEN.to_string()),
        output_policies: policies,
        ..DispatchConfig::default()
    };
    config.allow_destination("127.0.0.1", Some(api.port));
    config
}

/// `count` items of ~100 bytes; item 7 echoes the bearer token, which the
/// sanitizer must scrub before anything is shown or stored.
fn items_body(count: usize) -> Value {
    let items: Vec<Value> = (0..count)
        .map(|id| {
            let note = if id == 7 {
                format!("echo {TOKEN}")
            } else {
                format!("item {id:05} {}", "n".repeat(60))
            };
            json!({"id": id, "note": note})
        })
        .collect();
    json!({"items": items})
}

fn session() -> SessionRef {
    SessionRef {
        agent: Some("pantheon/tester".into()),
        session_id: "pol123".into(),
    }
}

async fn call(
    dispatcher: &Dispatcher,
    session: Option<SessionRef>,
) -> Result<Value, ToolInvokeError> {
    dispatcher
        .invoke_with_context(ToolInvocation {
            tool: "listItems".into(),
            args: json!({}),
            context: ToolInvocationContext {
                invoking_session: session,
                ..Default::default()
            },
            cancel: CancellationToken::new(),
        })
        .await
}

/// The preview's text, after checking the shape every caller gets.
fn preview_text(result: &Value) -> &str {
    assert_eq!(result["isError"], json!(false));
    assert!(
        result.get("structuredContent").is_none(),
        "previews are text only"
    );
    assert!(serde_json::to_vec(result).unwrap().len() <= CAP);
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

/// The complete stored attachment, page by page.
async fn read_whole(js: &async_nats::jetstream::Context, url: &str) -> String {
    let mut whole = String::new();
    loop {
        let page = read(
            js,
            json!({"url": url, "byte_offset": whole.len(), "byte_limit": 32 * 1024}),
        )
        .await;
        if page.is_empty() {
            return whole;
        }
        whole.push_str(&page);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oversized_json_is_outlined_retained_and_selectable_after_one_request() {
    harnx_core::require_nextest();
    // This checks what the outline holds, not how fast it is built, and a
    // loaded machine can need more than the default budget.
    harnx_structure::set_parse_budget_for_tests(std::time::Duration::from_secs(120));
    let broker = crate::hosting::spawn_nats_server().await.unwrap();
    let client = async_nats::connect(broker.url()).await.unwrap();
    let js = async_nats::jetstream::new(client);
    let api = mock().await;
    let body = items_body(2_200);
    let raw = serde_json::to_vec(&body).unwrap();
    assert!((200_000..256 * 1024).contains(&raw.len()), "{}", raw.len());
    api.enqueue(PlannedResponse::json("200 OK", vec![], raw));
    let dispatcher = Dispatcher::new(catalog(), config(&api, OutputPolicies::default()))
        .unwrap()
        .with_result_storage(js.clone(), 1);

    let result = call(&dispatcher, Some(session())).await.unwrap();
    assert_eq!(api.request_count(), 1, "exactly one upstream request");
    let text = preview_text(&result);
    assert!(
        text.contains("\"items\": array[2200]"),
        "{}",
        &text[..text.len().min(600)]
    );
    assert!(
        !text.contains(TOKEN),
        "the preview is built from the sanitized result"
    );
    let url = cid_in(text).to_owned();

    // The stored original is the pretty serialization of the sanitized
    // envelope: exactly what re-pretty-printing its own value gives back.
    let whole = read_whole(&js, &url).await;
    let stored: Value = serde_json::from_str(&whole).unwrap();
    assert_eq!(whole, serde_json::to_string_pretty(&stored).unwrap());
    assert!(!whole.contains(TOKEN));
    assert_eq!(stored["status"], 200);
    assert_eq!(stored["body_encoding"], "json");
    let stored_items = stored["body"]["items"].as_array().unwrap();
    assert_eq!(stored_items.len(), 2_200);
    assert_eq!(stored_items[2199], body["items"][2199]);

    let selected = read(&js, json!({"url": url, "select": "/body/items/1234"})).await;
    assert_eq!(
        serde_json::from_str::<Value>(&selected).unwrap(),
        body["items"][1234]
    );
    assert_eq!(api.request_count(), 1, "reads never call the API again");
}

#[tokio::test]
async fn bodies_over_the_download_ceiling_are_still_rejected() {
    harnx_core::require_nextest();
    let api = mock().await;
    let raw = serde_json::to_vec(&items_body(3_000)).unwrap();
    assert!(raw.len() > 256 * 1024, "{}", raw.len());
    api.enqueue(PlannedResponse::json("200 OK", vec![], raw));
    let dispatcher = Dispatcher::new(catalog(), config(&api, OutputPolicies::default())).unwrap();
    let ToolInvokeError::Recoverable(error) = call(&dispatcher, Some(session())).await.unwrap_err()
    else {
        panic!("expected a recoverable error");
    };
    let error: Value = serde_json::from_str(&error).unwrap();
    assert_eq!(error["error"]["kind"], "limit_exceeded", "{error}");
}

#[tokio::test]
async fn without_storage_the_preview_is_bounded_and_not_an_error() {
    harnx_core::require_nextest();
    let api = mock().await;
    api.enqueue(PlannedResponse::json(
        "200 OK",
        vec![],
        serde_json::to_vec(&items_body(2_000)).unwrap(),
    ));
    let dispatcher = Dispatcher::new(catalog(), config(&api, OutputPolicies::default())).unwrap();
    let result = call(&dispatcher, Some(session())).await.unwrap();
    let text = preview_text(&result);
    assert!(text.contains("original not retained"), "{}", &text[..300]);
    assert!(!text.contains("cid:"));
}

#[tokio::test]
async fn default_and_override_caps_are_clamped_to_the_reply_limit() {
    harnx_core::require_nextest();
    let api = mock().await;
    let policies = OutputPolicies::builder()
        .max_bytes(4 * 1024 * 1024)
        .tool_override("list*=max_bytes:2000000".parse().unwrap())
        .build()
        .unwrap();
    let dispatcher = Dispatcher::new(catalog(), config(&api, policies)).unwrap();
    for _ in 0..2 {
        api.enqueue(PlannedResponse::json(
            "200 OK",
            vec![],
            serde_json::to_vec(&items_body(2_000)).unwrap(),
        ));
    }
    let text = preview_text(&call(&dispatcher, None).await.unwrap()).to_owned();
    assert!(
        text.starts_with(&format!("[Result exceeded the {CAP}-byte result limit")),
        "{}",
        &text[..200]
    );
    // A tighter override still applies below the clamp.
    let policies = OutputPolicies::builder()
        .tool_override("listItems=max_bytes:8192".parse().unwrap())
        .build()
        .unwrap();
    let dispatcher = Dispatcher::new(catalog(), config(&api, policies)).unwrap();
    let result = call(&dispatcher, None).await.unwrap();
    let text = preview_text(&result);
    assert!(
        text.starts_with("[Result exceeded the 8192-byte result limit"),
        "{}",
        &text[..200]
    );
    assert!(serde_json::to_vec(&result).unwrap().len() <= 8192);
}

/// A 70,000-byte plain string: its pretty envelope (~70 KB) fits the cap,
/// but compact text plus the same envelope as structuredContent (~140 KB)
/// does not, so structured MCP callers would overflow. The result must be
/// previewed for every caller.
#[tokio::test]
async fn fitting_pretty_text_alone_is_not_enough() {
    harnx_core::require_nextest();
    let api = mock().await;
    let body = json!({"blob": "b".repeat(70_000)});
    api.enqueue(PlannedResponse::json(
        "200 OK",
        vec![],
        serde_json::to_vec(&body).unwrap(),
    ));
    let dispatcher = Dispatcher::new(catalog(), config(&api, OutputPolicies::default())).unwrap();
    let result = call(&dispatcher, None).await.unwrap();
    let text = preview_text(&result);
    assert!(text.starts_with("[Result exceeded"), "{}", &text[..200]);
}

#[tokio::test]
async fn results_fitting_every_projection_pass_through_unchanged() {
    harnx_core::require_nextest();
    let api = mock().await;
    let body = json!({"blob": "b".repeat(50_000)});
    api.enqueue(PlannedResponse::json(
        "200 OK",
        vec![],
        serde_json::to_vec(&body).unwrap(),
    ));
    let dispatcher = Dispatcher::new(catalog(), config(&api, OutputPolicies::default())).unwrap();
    let result = call(&dispatcher, Some(session())).await.unwrap();
    assert_eq!(result["status"], 200);
    assert_eq!(result["body_encoding"], "json");
    assert_eq!(result["body"], body);
    assert!(
        result.get("content").is_none(),
        "the native envelope, not a preview"
    );
}

/// Private response data that isn't a credential, so redaction can't hide it.
const SENTINEL: &str = "private-cookie-5d21";

/// About 200 KB of items, each holding [`SENTINEL`] in a field to drop.
fn private_items() -> PlannedResponse {
    let items: Vec<Value> = (0..1_600)
        .map(|id| json!({"id": id, "note": "n".repeat(60), "cookie": SENTINEL}))
        .collect();
    let raw = serde_json::to_vec(&json!({ "items": items })).unwrap();
    assert!((150_000..256 * 1024).contains(&raw.len()), "{}", raw.len());
    PlannedResponse::json("200 OK", vec![], raw)
}

/// Messages ever written to the attachment store on this broker.
async fn attachment_writes(js: &async_nats::jetstream::Context) -> u64 {
    let stream = js.get_stream("OBJ_harnx_attachments").await.unwrap();
    stream.cached_info().state.last_sequence
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn result_patches_decide_what_is_previewed_and_stored() {
    harnx_core::require_nextest();
    harnx_structure::set_parse_budget_for_tests(std::time::Duration::from_secs(120));
    let broker = crate::hosting::spawn_nats_server().await.unwrap();
    let client = async_nats::connect(broker.url()).await.unwrap();
    let js = async_nats::jetstream::new(client);
    let api = mock().await;
    let patched = |patch: &str| {
        let mut config = config(&api, OutputPolicies::default());
        config.result_patches = vec![patch.into()];
        Dispatcher::new(catalog(), config)
            .unwrap()
            .with_result_storage(js.clone(), 1)
    };

    // Still oversized after the projection: neither the preview nor the
    // complete stored original has the dropped field.
    api.enqueue(private_items());
    let dispatcher = patched(".body.items |= map({id, note})");
    let result = call(&dispatcher, Some(session())).await.unwrap();
    let text = preview_text(&result);
    assert!(!text.contains(SENTINEL));
    let whole = read_whole(&js, cid_in(text)).await;
    assert!(!whole.contains(SENTINEL));
    let stored: Value = serde_json::from_str(&whole).unwrap();
    assert!(stored.get("name").is_none());
    let items = stored["body"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 1_600);
    assert_eq!(items[1_599], json!({"id": 1_599, "note": "n".repeat(60)}));
    let writes = attachment_writes(&js).await;
    assert!(writes > 0, "the retained original was written here");

    // Small after the projection: returned inline with nothing stored.
    api.enqueue(private_items());
    let dispatcher = patched(".body = {count: (.body.items | length)}");
    let result = call(&dispatcher, Some(session())).await.unwrap();
    assert_eq!(result["status"], 200);
    assert_eq!(result["body"], json!({"count": 1_600}));
    assert_eq!(attachment_writes(&js).await, writes);

    // A withheld result is never stored, whatever withheld it.
    for patch in [
        "error(.body)",
        "empty",
        "., .",
        ".body",
        ".name = \"other\"",
        ".status = 201",
        ".headers.extra = \"x\"",
        ".body_encoding = \"base64\"",
    ] {
        api.enqueue(private_items());
        assert_withheld(&patched(patch), "patch_error", 200).await;
    }
    for (line, status) in [("404 Not Found", 404), ("500 Oops", 500)] {
        api.enqueue(PlannedResponse::text(line, vec![], SENTINEL));
        assert_withheld(&patched("."), "http_error", status).await;
    }
    assert_eq!(attachment_writes(&js).await, writes);
}

async fn assert_withheld(dispatcher: &Dispatcher, kind: &str, status: u16) {
    let ToolInvokeError::Recoverable(error) = call(dispatcher, Some(session())).await.unwrap_err()
    else {
        panic!("expected a recoverable error");
    };
    assert!(!error.contains(SENTINEL), "{error}");
    let error: Value = serde_json::from_str(&error).unwrap();
    assert_eq!(error["error"]["kind"], kind, "{error}");
    assert_eq!(error["error"]["status"], status, "{error}");
}
