//! Complete Exa replies, not upstream per-document limits, determine policy size.

use harnx_core::cid_url::CidUrl;
use harnx_exa_tools::{format, server::model, ExaToolset};
use harnx_toolset::{
    SessionRef, ToolInvocation, ToolInvocationContext, ToolInvokeError, Toolset as _,
    CAPABILITY_STRUCTURED_RESULT,
};
use harnx_toolset_server::output_policy::{OutputPolicies, ResultShape};
use rmcp::model::{CallToolResult, ContentBlock};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const CAP: usize = 131_072;
const TOOLS: [&str; 2] = ["web_search_exa", "web_fetch_exa"];

fn set_key() {
    harnx_core::require_nextest();
    // SAFETY: nextest isolates tests in separate processes. Set before starting requests.
    unsafe { std::env::set_var("EXA_API_KEY", "deterministic-test-key") };
}

fn session() -> SessionRef {
    SessionRef {
        agent: Some("pantheon/tester".into()),
        session_id: "Exapol".into(),
    }
}

fn route(tool: &str) -> &str {
    if tool == "web_search_exa" {
        "/search"
    } else {
        "/contents"
    }
}

fn args(tool: &str) -> Value {
    if tool == "web_search_exa" {
        json!({"query": "deterministic fixture", "numResults": 60})
    } else {
        json!({"urls": ["https://fixture.test"], "maxCharacters": 3000})
    }
}

fn body(count: usize, text: &str) -> Value {
    json!({"results": (0..count).map(|id| json!({
        "id": format!("doc-{id}"),
        "title": format!("Document {id}"),
        "url": format!("https://fixture.test/{id}"),
        "text": format!("{text}\ncomplete-suffix-{id}")
    })).collect::<Vec<_>>()})
}

fn original(tool: &str, body: &Value) -> Value {
    let text = if tool == "web_search_exa" {
        format::format_search(
            &serde_json::from_value::<model::SearchResponse>(body.clone()).unwrap(),
        )
    } else {
        format::format_contents(
            &serde_json::from_value::<model::ContentsResponse>(body.clone()).unwrap(),
        )
    };
    serde_json::to_value(CallToolResult::success(vec![ContentBlock::text(text)])).unwrap()
}

async fn serve(body: Value) -> MockServer {
    let mock = MockServer::start().await;
    for tool in TOOLS {
        Mock::given(method("POST"))
            .and(path(route(tool)))
            .respond_with(ResponseTemplate::new(200).set_body_json(&body))
            .mount(&mock)
            .await;
    }
    mock
}

async fn call(
    toolset: &ExaToolset,
    tool: &str,
    owner: Option<SessionRef>,
    structured: bool,
) -> Result<Value, ToolInvokeError> {
    let mut context = ToolInvocationContext {
        invoking_session: owner,
        ..Default::default()
    };
    if structured {
        context
            .capabilities
            .insert(CAPABILITY_STRUCTURED_RESULT.into());
    }
    toolset
        .invoke_with_context(ToolInvocation {
            tool: tool.into(),
            args: args(tool),
            context,
            cancel: CancellationToken::new(),
        })
        .await
}

fn preview(result: &Value, cap: usize) -> &str {
    assert_eq!(result["isError"], false);
    let bytes = serde_json::to_vec(result).unwrap();
    assert!(bytes.len() <= cap, "{} > {cap}", bytes.len());
    assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), *result);
    assert!(result.get("structuredContent").is_none());
    result["content"][0]["text"].as_str().unwrap()
}

fn unretained(result: &Value, cap: usize) {
    let text = preview(result, cap);
    assert!(text.contains("original not retained"), "{text}");
    assert!(!text.contains("cid:"), "{text}");
}

struct Broker {
    _server: harnx_test_bins::NatsServerHandle,
    js: async_nats::jetstream::Context,
}

impl Broker {
    async fn start() -> Self {
        let server = harnx_test_bins::spawn_nats_server()
            .await
            .unwrap()
            .expect("pinned nats-server required");
        let client = async_nats::connect(server.url()).await.unwrap();
        Self {
            _server: server,
            js: async_nats::jetstream::new(client),
        }
    }

    fn toolset(&self, mock: &MockServer) -> ExaToolset {
        ExaToolset::with_base_url(mock.uri()).with_result_storage(self.js.clone(), 1)
    }

    async fn retained(&self, result: &Value) -> String {
        let text = preview(result, CAP);
        let cid = text
            .split_whitespace()
            .find(|word| word.starts_with("cid:media:"))
            .expect("retained attachment reference")
            .trim_end_matches(['.', ',', ')', ']', ';']);
        let cid = CidUrl::parse(cid).unwrap();
        assert_eq!(cid.session().session_id, "Exapol");
        assert_eq!(cid.session().agent.as_deref(), Some("pantheon/tester"));
        let store = self
            .js
            .get_object_store(harnx_blob_store::ATTACHMENTS_BUCKET)
            .await
            .unwrap();
        let (bytes, _) = harnx_blob_store::get_media(&store, &cid)
            .await
            .unwrap()
            .unwrap();
        String::from_utf8(bytes).unwrap()
    }
}

#[tokio::test]
async fn nats_both_tools_bound_aggregate_and_escaping_heavy_results_and_retain_complete_text() {
    set_key();
    let broker = Broker::start().await;
    // Many individually small documents exceed the aggregate budget. Escaping-heavy
    // text separately fits as raw UTF-8 but not as the actual serialized result.
    for fixture in [
        body(60, &"x".repeat(2900)),
        body(1, &"\u{1}\"\\é😀".repeat(9000)),
    ] {
        let mock = serve(fixture.clone()).await;
        for tool in TOOLS {
            let expected = original(tool, &fixture);
            assert!(serde_json::to_vec(&expected).unwrap().len() > CAP);
            if fixture["results"].as_array().unwrap().len() == 1 {
                assert!(expected["content"][0]["text"].as_str().unwrap().len() < CAP);
            }
            let toolset = broker.toolset(&mock);
            for structured in [false, true] {
                let result = call(&toolset, tool, Some(session()), structured)
                    .await
                    .unwrap();
                let text = preview(&result, CAP);
                assert!(text.contains("exceeded"));
                let stored = broker.retained(&result).await;
                assert_eq!(stored, expected["content"][0]["text"].as_str().unwrap());
                assert!(
                    stored.ends_with(if fixture["results"].as_array().unwrap().len() == 1 {
                        "complete-suffix-0"
                    } else {
                        "complete-suffix-59"
                    })
                );
            }
        }
    }
}

#[tokio::test]
async fn nats_fitting_results_and_exact_cap_are_unchanged_without_opening_storage() {
    set_key();
    let broker = Broker::start().await;
    let fixture = body(1, &"fitting é😀\"\\".repeat(100));
    let mock = serve(fixture.clone()).await;
    for tool in TOOLS {
        let expected = original(tool, &fixture);
        let cap = serde_json::to_vec(&expected).unwrap().len();
        let policies = OutputPolicies::builder()
            .max_bytes(cap)
            .shape(ResultShape::Raw)
            .build()
            .unwrap();
        let toolset = ExaToolset::with_base_url(mock.uri())
            .with_output_policies(policies)
            .with_result_storage(broker.js.clone(), 1);
        for owner in [None, Some(session())] {
            for structured in [false, true] {
                assert_eq!(
                    call(&toolset, tool, owner.clone(), structured)
                        .await
                        .unwrap(),
                    expected
                );
            }
        }
        assert_eq!(
            toolset
                .invoke(tool, args(tool), CancellationToken::new())
                .await
                .unwrap(),
            expected
        );
        let policies = OutputPolicies::builder()
            .max_bytes(cap - 1)
            .build()
            .unwrap();
        let cut = ExaToolset::with_base_url(mock.uri()).with_output_policies(policies);
        unretained(&call(&cut, tool, None, false).await.unwrap(), cap - 1);
    }
    assert!(broker
        .js
        .get_object_store(harnx_blob_store::ATTACHMENTS_BUCKET)
        .await
        .is_err());
    assert!(ExaToolset::new()
        .tools()
        .iter()
        .all(|spec| spec.script_output().is_none()));
}

#[tokio::test]
async fn nats_overrides_raw_disabled_retention_missing_storage_and_invalid_session() {
    set_key();
    let broker = Broker::start().await;
    let fixture = body(2, &"payload ".repeat(1000));
    let mock = serve(fixture.clone()).await;
    for tool in TOOLS {
        let policies = OutputPolicies::builder()
            .tool_override(
                format!("{tool}=max_bytes:2048,shape:raw,retain:false,outline:false")
                    .parse()
                    .unwrap(),
            )
            .build()
            .unwrap();
        let toolset = ExaToolset::with_base_url(mock.uri())
            .with_output_policies(policies)
            .with_result_storage(broker.js.clone(), 1);
        let result = call(&toolset, tool, Some(session()), false).await.unwrap();
        unretained(&result, 2048);
        assert!(
            !preview(&result, 2048).contains("payload"),
            "raw returns notice only"
        );
        let other = TOOLS.into_iter().find(|name| *name != tool).unwrap();
        assert_eq!(
            call(&toolset, other, Some(session()), false).await.unwrap(),
            original(other, &fixture)
        );
    }
    let large = serve(body(60, &"x".repeat(2900))).await;
    let stored = broker.toolset(&large);
    let absent = ExaToolset::with_base_url(large.uri());
    for tool in TOOLS {
        for owner in [
            None,
            Some(SessionRef {
                session_id: "invalid/session".into(),
                ..session()
            }),
        ] {
            unretained(&call(&stored, tool, owner, false).await.unwrap(), CAP);
        }
        unretained(
            &call(&absent, tool, Some(session()), false).await.unwrap(),
            CAP,
        );
        unretained(
            &absent
                .invoke(tool, args(tool), CancellationToken::new())
                .await
                .unwrap(),
            CAP,
        );
    }
    assert!(broker
        .js
        .get_object_store(harnx_blob_store::ATTACHMENTS_BUCKET)
        .await
        .is_err());
}

#[tokio::test]
async fn nats_storage_open_and_write_failures_preserve_success_without_fake_cid() {
    set_key();
    let broker = Broker::start().await;
    let mock = serve(body(60, &"x".repeat(2900))).await;
    let mut unavailable =
        async_nats::jetstream::with_prefix(broker.js.client().clone(), "UNAVAILABLE.API");
    unavailable.set_timeout(std::time::Duration::from_millis(100));
    let missing = ExaToolset::with_base_url(mock.uri()).with_result_storage(unavailable, 1);
    for tool in TOOLS {
        unretained(
            &call(&missing, tool, Some(session()), false).await.unwrap(),
            CAP,
        );
    }
    let toolset = broker.toolset(&mock);
    let first = call(&toolset, TOOLS[0], Some(session()), false)
        .await
        .unwrap();
    broker.retained(&first).await;
    // Keep ResultLimits' initialized store handle but remove its backing stream.
    broker
        .js
        .delete_stream("OBJ_harnx_attachments")
        .await
        .unwrap();
    for tool in TOOLS {
        unretained(
            &call(&toolset, tool, Some(session()), false).await.unwrap(),
            CAP,
        );
    }
}

#[tokio::test]
async fn both_tools_preserve_upstream_errors_with_policy_enabled() {
    set_key();
    for (status, message) in [
        (401, "❌ Error: Invalid or unauthorized API key"),
        (
            429,
            "❌ Error: Exa API rate limit exceeded. Please wait before making another request.",
        ),
        (500, "❌ Error: Exa API request failed with status 500"),
    ] {
        let mock = MockServer::start().await;
        for tool in TOOLS {
            Mock::given(method("POST"))
                .and(path(route(tool)))
                .respond_with(ResponseTemplate::new(status))
                .expect(2)
                .mount(&mock)
                .await;
        }
        let policies = OutputPolicies::builder().max_bytes(1024).build().unwrap();
        let toolset = ExaToolset::with_base_url(mock.uri()).with_output_policies(policies);
        for tool in TOOLS {
            for structured in [false, true] {
                let error = call(&toolset, tool, Some(session()), structured)
                    .await
                    .unwrap_err();
                assert!(
                    matches!(error, ToolInvokeError::Recoverable(ref text) if text == message),
                    "{error:?}"
                );
            }
        }
    }
}
