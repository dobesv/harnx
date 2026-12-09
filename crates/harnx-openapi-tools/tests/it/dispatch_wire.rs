use std::sync::Arc;

use base64::{engine::general_purpose::STANDARD, Engine};
use harnx_openapi_tools::{
    dispatch::{DispatchConfig, DispatchLimits, Dispatcher},
    Catalog, SpecDocument,
};
use harnx_toolset::{ToolInvokeError, Toolset};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use crate::dispatch_recorder::{MockRecorder, PlannedResponse};

const PREFIX: &str = "/ex/jira/cloud";

fn oas(paths: Value) -> Catalog {
    catalog(
        json!({"openapi":"3.0.3","servers":[{"url":"https://unused.example/ignored"}],"paths":paths}),
    )
}

fn catalog(document: Value) -> Catalog {
    Catalog::build(&SpecDocument::from_value(document).unwrap(), "wire").unwrap()
}

async fn recorder() -> MockRecorder {
    MockRecorder::spawn_http(Arc::new(|_| {
        PlannedResponse::empty("204 No Content", vec![])
    }))
    .await
}

fn config(mock: &MockRecorder) -> DispatchConfig {
    let mut config = DispatchConfig {
        base_url: Some(mock.url(PREFIX)),
        ..Default::default()
    };
    config.allow_destination("127.0.0.1", Some(mock.port));
    config
}

async fn invoke(
    dispatcher: &Dispatcher,
    tool: &str,
    args: Value,
) -> Result<Value, ToolInvokeError> {
    dispatcher
        .invoke(tool, args, CancellationToken::new())
        .await
}

fn err(error: ToolInvokeError, kind: &str) -> Value {
    let ToolInvokeError::Recoverable(text) = error else {
        panic!("expected recoverable error")
    };
    let payload: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(payload["error"]["kind"], kind, "{payload}");
    payload
}

fn json_operation(id: &str, schema: Value) -> Value {
    json!({"operationId":id,"requestBody":{"required":true,"content":{"application/json":{"schema":schema}}},"responses":{}})
}

#[tokio::test]
async fn direct_json_object_scalar_array_and_null_are_the_wire_body() {
    harnx_core::require_nextest();
    let mock = recorder().await;
    let catalog = oas(json!({
        "/object":{"post":json_operation("object",json!({"type":"object"}))},
        "/array":{"put":json_operation("array",json!({"type":"array","items":{"type":"number"}}))},
        "/scalar":{"patch":json_operation("scalar",json!({"type":"string","nullable":true}))}
    }));
    let dispatcher = Dispatcher::new(catalog, config(&mock)).unwrap();
    let cases = [
        ("object", "POST", json!({"message":"hi"})),
        ("array", "PUT", json!([1, 2])),
        ("scalar", "PATCH", json!("hi")),
        ("scalar", "PATCH", Value::Null),
    ];
    for (tool, _, input) in &cases {
        let result = invoke(&dispatcher, tool, json!({"body":input}))
            .await
            .unwrap();
        assert_eq!(
            result,
            json!({"status":204,"headers":{},"body_encoding":"empty","body":null})
        );
    }
    for (request, (tool, method, input)) in mock.requests().into_iter().zip(cases) {
        assert_eq!(request.method, method);
        assert_eq!(request.target, format!("{PREFIX}/{tool}"));
        assert_eq!(request.header("content-type"), Some("application/json"));
        assert_eq!(request.body, input.to_string().as_bytes());
    }
    assert_eq!(mock.request_count(), 4);
}

#[tokio::test]
async fn numeric_credentials_are_scrubbed_in_success_and_http_error_projections() {
    harnx_core::require_nextest();
    let mock = recorder().await;
    let catalog = oas(json!({"/echo":{"get":{"operationId":"echo","responses":{}}}}));
    let mut config = config(&mock);
    config.headers.push("X-Api-Key: 422".into());
    let dispatcher = Dispatcher::new(catalog, config).unwrap();

    mock.enqueue(PlannedResponse::json(
        "200 OK",
        vec![],
        r#"{"credential":422,"count":7,"enabled":true,"optional":null}"#,
    ));
    let success = invoke(&dispatcher, "echo", json!({})).await.unwrap();
    assert_eq!(success["status"], json!(200));
    assert_eq!(
        success["body"],
        json!({
            "credential":"[redacted]",
            "count":7,
            "enabled":true,
            "optional":null
        })
    );

    mock.enqueue(PlannedResponse::json(
        "422 Unprocessable Entity",
        vec![],
        r#"{"credential":422,"code":7,"message":"rejected"}"#,
    ));
    let failure = err(
        invoke(&dispatcher, "echo", json!({})).await.unwrap_err(),
        "http_error",
    );
    assert_eq!(failure["error"]["status"], json!(422));
    let detail = failure["error"]["message"]
        .as_str()
        .unwrap()
        .strip_prefix("upstream returned HTTP 422: ")
        .unwrap();
    let detail: Value = serde_json::from_str(detail).unwrap();
    assert_eq!(
        detail,
        json!({"credential":"[redacted]","code":7,"message":"rejected"})
    );
    assert_eq!(mock.request_count(), 2);
    assert!(mock
        .requests()
        .iter()
        .all(|request| request.header("x-api-key") == Some("422")));
}

#[tokio::test]
async fn location_paths_with_encoded_secrets_are_omitted_but_benign_paths_are_preserved() {
    harnx_core::require_nextest();
    let mock = recorder().await;
    let catalog = oas(json!({"/echo":{"get":{"operationId":"echo","responses":{}}}}));
    let mut config = config(&mock);
    config.headers.extend([
        "X-Partial-Key: partial+/path".into(),
        "X-Mixed-Key: mixed//hex".into(),
    ]);
    let dispatcher = Dispatcher::new(catalog, config).unwrap();

    let partial = "https://files.example.com/download/partial+%2Fpath?sig=hidden#fragment";
    let mixed = "https://files.example.com/download/mixed%2f%2Fhex/next";
    let benign = "https://user:pass@files.example.com/assets/a%2Fb+item?sig=hidden#fragment";
    for location in [partial, mixed, benign] {
        assert!(
            url::Url::parse(location).is_ok(),
            "invalid test URL: {location}"
        );
    }

    for location in [partial, mixed] {
        mock.enqueue(PlannedResponse::empty(
            "303 See Other",
            vec![("Location", location)],
        ));
        let result = invoke(&dispatcher, "echo", json!({})).await.unwrap();
        assert_eq!(result["headers"]["location"], "[invalid location]");
        assert!(!result.to_string().contains("partial+/path"));
        assert!(!result.to_string().contains("mixed//hex"));
    }

    mock.enqueue(PlannedResponse::empty(
        "303 See Other",
        vec![("Location", benign)],
    ));
    let result = invoke(&dispatcher, "echo", json!({})).await.unwrap();
    assert_eq!(
        result["headers"]["location"],
        "https://files.example.com/assets/a%2Fb+item"
    );
    assert_eq!(result["status"], 303);
    assert_eq!(mock.request_count(), 3);
}

#[tokio::test]
async fn multi_layer_encoded_location_secrets_are_omitted_and_benign_paths_preserved() {
    harnx_core::require_nextest();
    let mock = recorder().await;
    let catalog = oas(json!({"/echo":{"get":{"operationId":"echo","responses":{}}}}));
    let mut config = config(&mock);
    config.headers.push("X-Multi-Key: double+/secret".into());
    let dispatcher = Dispatcher::new(catalog, config).unwrap();

    let double_encoded = "https://files.example.com/dl/double+%252Fsecret?sig=hidden#fragment";
    let beyond_limit = "https://files.example.com/dl/double+%252525252Fsecret";
    let benign = "https://user:pass@files.example.com/assets/a%2Fb+item?sig=hidden#fragment";
    for location in [double_encoded, beyond_limit, benign] {
        assert!(
            url::Url::parse(location).is_ok(),
            "invalid test URL: {location}"
        );
    }

    for location in [double_encoded, beyond_limit] {
        mock.enqueue(PlannedResponse::empty(
            "303 See Other",
            vec![("Location", location)],
        ));
        let result = invoke(&dispatcher, "echo", json!({})).await.unwrap();
        assert_eq!(result["headers"]["location"], "[invalid location]");
        assert!(!result.to_string().contains("double+/secret"));
    }

    mock.enqueue(PlannedResponse::empty(
        "303 See Other",
        vec![("Location", benign)],
    ));
    let result = invoke(&dispatcher, "echo", json!({})).await.unwrap();
    assert_eq!(
        result["headers"]["location"],
        "https://files.example.com/assets/a%2Fb+item"
    );
    assert_eq!(result["status"], 303);
    assert_eq!(mock.request_count(), 3);
}

#[tokio::test]
async fn non_identity_content_encoding_is_recoverable_without_exposing_body() {
    harnx_core::require_nextest();
    let mock = recorder().await;
    let catalog = oas(json!({"/content":{"get":{"operationId":"content","responses":{}}}}));
    let dispatcher = Dispatcher::new(catalog, config(&mock)).unwrap();

    mock.enqueue(PlannedResponse::Http {
        status: "200 OK".into(),
        headers: vec![
            ("Content-Type".into(), "application/octet-stream".into()),
            ("Content-Encoding".into(), "gzip".into()),
        ],
        body: vec![
            0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03, 0x2b, 0x28, 0xca, 0x2c,
            0x4b, 0x2c, 0x49, 0x55, 0x28, 0x4a, 0x2d, 0x2e, 0xc8, 0xcf, 0x2b, 0x4e, 0x55, 0x48,
            0xca, 0x4f, 0xa9, 0x54, 0x28, 0x4e, 0xcd, 0x2b, 0xc9, 0xcc, 0x4b, 0xcd, 0x01, 0x00,
            0x7e, 0x18, 0xaf, 0x6f, 0x1e, 0x00, 0x00, 0x00,
        ],
    });
    let failure = err(
        invoke(&dispatcher, "content", json!({})).await.unwrap_err(),
        "transport_error",
    );
    assert_eq!(
        failure,
        json!({
            "error": {
                "kind": "transport_error",
                "message": "upstream used an unsupported HTTP content encoding",
                "status": 200
            }
        })
    );
    assert!(!failure.to_string().contains("base64"));
    assert!(!failure
        .to_string()
        .contains("private response body sentinel"));

    mock.enqueue(PlannedResponse::json(
        "200 OK",
        vec![("Content-Encoding", "identity")],
        r#"{"accepted":true,"value":"plain-body"}"#,
    ));
    let accepted = invoke(&dispatcher, "content", json!({})).await.unwrap();
    assert_eq!(accepted["status"], 200);
    assert_eq!(accepted["body_encoding"], "json");
    assert_eq!(
        accepted["body"],
        json!({"accepted":true,"value":"plain-body"})
    );
    assert_eq!(mock.request_count(), 2);
}

#[tokio::test]
async fn oas_default_form_and_simple_explode_wire_serialization() {
    harnx_core::require_nextest();
    let mock = recorder().await;
    let map = json!({"type":"object","additionalProperties":{"type":"string"}});
    let array = json!({"type":"array","items":{"type":"string"}});
    let dispatcher = Dispatcher::new(oas(json!({"/route/{obj}/{list}":{"get":{
        "operationId":"styles","parameters":[
            {"name":"obj","in":"path","required":true,"style":"simple","explode":true,"schema":map},
            {"name":"list","in":"path","required":true,"schema":array},
            {"name":"q","in":"query","schema":array},
            {"name":"csv","in":"query","explode":false,"schema":array},
            {"name":"cols","in":"query","schema":map},
            {"name":"kv","in":"query","explode":false,"schema":map},
            {"name":"s","in":"query","style":"simple","explode":true,"schema":map},
            {"name":"X-Options","in":"header","explode":true,"schema":map},
            {"name":"X-Modes","in":"header","schema":array}
        ],"responses":{}
    }}})), config(&mock)).unwrap();
    invoke(&dispatcher, "styles", json!({
        "path":{"obj":{"a":"a/b","b":"{other}"},"list":["x,y","z"]},
        "query":{"q":["a&b","two words"],"csv":["a,b","c"],"cols":{"p":"x=y","u":"ü"},"kv":{"key":"v+v"},"s":{"m":"n z"}},
        "headers":{"x-options":{"a":"b","c":"d"},"X-Modes":["read","write"]}
    })).await.unwrap();
    let req = &mock.requests()[0];
    assert_eq!(req.target, format!("{PREFIX}/route/a=a%2Fb,b=%7Bother%7D/x%2Cy,z?q=a%26b&q=two%20words&csv=a%2Cb,c&p=x%3Dy&u=%C3%BC&kv=key,v%2Bv&s=m=n%20z"));
    assert_eq!(req.header("x-options"), Some("a=b,c=d"));
    assert_eq!(req.header("x-modes"), Some("read,write"));
}

#[tokio::test]
async fn swagger_csv_and_multi_are_distinct_on_query_and_form_wire() {
    harnx_core::require_nextest();
    let mock = recorder().await;
    let document = json!({"swagger":"2.0","host":"unused.invalid","basePath":"/ignored",
    "consumes":["application/x-www-form-urlencoded"],"paths":{"/form":{"post":{
        "operationId":"form","parameters":[
            {"name":"q1","in":"query","type":"array","items":{"type":"string"}},
            {"name":"q2","in":"query","type":"array","items":{"type":"string"},"collectionFormat":"multi"},
            {"name":"csv","in":"formData","type":"array","required":true,"items":{"type":"string"}},
            {"name":"repeat","in":"formData","type":"array","items":{"type":"string"},"collectionFormat":"multi"}
        ],"responses":{}
    }}}});
    let d = Dispatcher::new(catalog(document), config(&mock)).unwrap();
    invoke(&d,"form",json!({"query":{"q1":["x","y"],"q2":["x","y"]},"body":{
        "content_type":"application/x-www-form-urlencoded","encoding":"form","fields":[
            {"name":"csv","value":"x"},{"name":"repeat","value":"a b"},{"name":"csv","value":"y"},{"name":"repeat","value":"c+d"}
        ]
    }})).await.unwrap();
    let req = &mock.requests()[0];
    assert_eq!(req.target, format!("{PREFIX}/form?q1=x,y&q2=x&q2=y"));
    assert_eq!(req.body, b"csv=x%2Cy&repeat=a+b&repeat=c%2Bd");
}

fn protected_routes() -> Catalog {
    catalog(json!({"openapi":"3.0.3", "components":{"securitySchemes":{
        "header-key":{"type":"apiKey","in":"header","name":"X-API-Key"},
        "query-key":{"type":"apiKey","in":"query","name":"key"},
        "cookie-key":{"type":"apiKey","in":"cookie","name":"session"}
    }},"paths":{"/items/{id}":{"get":{
        "operationId":"get","parameters":[
            {"name":"id","in":"path","required":true,"schema":{"type":"string"}},
            {"name":"X-Fixed","in":"header","required":true,"schema":{"type":"string"}},
            {"name":"X-Trace","in":"header","schema":{"type":"string"}},
            {"name":"token","in":"query","schema":{"type":"string"}},
            {"name":"expansion","in":"query","schema":{"type":"object","additionalProperties":{"type":"string"}}}
        ],"responses":{}
    }}}}))
}

#[tokio::test]
async fn protected_model_arguments_and_traversal_fail_before_any_http() {
    harnx_core::require_nextest();
    let mock = recorder().await;
    let mut config = config(&mock);
    config.headers = vec!["X-Api-Key: operator-only".into(), "X-Fixed: fixed".into()];
    config.allow_headers = vec!["Range".into()];
    let d = Dispatcher::new(protected_routes(), config).unwrap();
    let reject = [
        json!({"path":{"id":".."}}),
        json!({"path":{"id":"%252e%252e/else"}}),
        json!({"path":{"id":"safe\\..\\else"}}),
        json!({"path":{"id":"x"},"base_url":"https://else.invalid"}),
        json!({"path":{"id":"x"},"query":{"key":"model"}}),
        json!({"path":{"id":"x"},"query":{"expansion":{"key":"model"}}}),
        json!({"path":{"id":"x"},"headers":{"X-Trace":"ok\r\nInjected: yes"}}),
        json!({"path":{"id":"x"},"headers":{"X-Trace":"x","x-trace":"y"}}),
    ];
    for args in reject {
        err(invoke(&d, "get", args).await.unwrap_err(), "invalid_input");
    }
    for header in [
        "x-api-key",
        "x-fixed",
        "authorization",
        "Proxy-Authorization",
        "COOKIE",
        "Host",
        "content-type",
        "Te",
        "Via",
        "X-Forwarded-Host",
        "X-HTTP-Method-Override",
        "Content-Length",
    ] {
        err(
            invoke(
                &d,
                "get",
                json!({"path":{"id":"x"},"headers":{(header):"model"}}),
            )
            .await
            .unwrap_err(),
            "invalid_input",
        );
    }
    assert_eq!(mock.accept_count(), 0);
    let args = json!({"path":{"id":"//else.invalid/a?b#c"},"query":{"token":"ordinary"},"headers":{"range":"bytes=0-10"}});
    let spec = &d.tools()[0];
    assert!(jsonschema::is_valid(&spec.input_schema, &args));
    invoke(&d, "get", args).await.unwrap();
    let req = &mock.requests()[0];
    assert_eq!(
        req.target,
        format!("{PREFIX}/items/%2F%2Felse.invalid%2Fa%3Fb%23c?token=ordinary")
    );
    assert_eq!(req.header("range"), Some("bytes=0-10"));
    assert_eq!(req.header("x-api-key"), Some("operator-only"));
    assert_eq!(req.header("x-fixed"), Some("fixed"));
}

fn payload_catalog() -> Catalog {
    oas(json!({"/transfer":{"post":{
        "operationId":"transfer","requestBody":{"content":{
            "application/octet-stream":{"schema":{"type":"string","format":"binary"}},
            "text/plain":{"schema":{"type":"string"}}
        }},"responses":{}
    }}}))
}

fn binary_input(bytes: &[u8]) -> Value {
    json!({"body":{"content_type":"application/octet-stream","encoding":"base64","base64":STANDARD.encode(bytes)}})
}

fn text_input(text: &str) -> Value {
    json!({"body":{"content_type":"text/plain","encoding":"text","text":text}})
}

#[tokio::test]
async fn request_limits_measure_hosted_escaping_and_base64_before_http() {
    harnx_core::require_nextest();
    let mock = recorder().await;
    let d = Dispatcher::new(payload_catalog(), config(&mock)).unwrap();
    err(
        invoke(&d, "transfer", text_input(&"\0".repeat(68 * 1024)))
            .await
            .unwrap_err(),
        "limit_exceeded",
    );
    err(
        invoke(&d, "transfer", binary_input(&vec![0xff; 257 * 1024]))
            .await
            .unwrap_err(),
        "limit_exceeded",
    );
    err(invoke(&d,"transfer",json!({"body":{"content_type":"application/octet-stream","encoding":"base64","base64":"%%%"}})).await.unwrap_err(),"invalid_input");
    assert_eq!(mock.accept_count(), 0);
    let binary = vec![0xff; 255 * 1024];
    let escaped = "\0".repeat(62 * 1024);
    invoke(&d, "transfer", binary_input(&binary)).await.unwrap();
    invoke(&d, "transfer", text_input(&escaped)).await.unwrap();
    let requests = mock.requests();
    assert_eq!(requests[0].body, binary);
    assert_eq!(requests[1].body, escaped.as_bytes());
}

#[tokio::test]
async fn response_limits_distinguish_near_budget_binary_and_escaped_text_from_overflow() {
    harnx_core::require_nextest();
    let mock = recorder().await;
    let d = Dispatcher::new(payload_catalog(), config(&mock)).unwrap();
    let bytes = vec![0xff; 43 * 1024];
    mock.enqueue(PlannedResponse::Http {
        status: "206 Partial Content".into(),
        headers: vec![
            ("Content-Type".into(), "application/octet-stream".into()),
            ("Content-Range".into(), "bytes 0-44031/50000".into()),
        ],
        body: bytes.clone(),
    });
    let binary = invoke(&d, "transfer", json!({})).await.unwrap();
    assert_eq!(
        binary,
        json!({"status":206,"headers":{"content-type":"application/octet-stream","content-range":"bytes 0-44031/50000"},"body_encoding":"base64","body":STANDARD.encode(bytes)})
    );
    let text = "\0".repeat(9 * 1024);
    mock.enqueue(PlannedResponse::text("200 OK", vec![], text.clone()));
    assert_eq!(
        invoke(&d, "transfer", json!({})).await.unwrap()["body"],
        text
    );
    mock.enqueue(PlannedResponse::text(
        "200 OK",
        vec![],
        "\0".repeat(10 * 1024),
    ));
    // Over the inline cap only once escaped and duplicated into
    // structuredContent: a successful text-only preview, not an error.
    let preview = invoke(&d, "transfer", json!({})).await.unwrap();
    assert_eq!(preview["isError"], json!(false));
    assert!(
        preview.get("structuredContent").is_none(),
        "{}",
        preview.to_string().len()
    );
    let text = preview["content"][0]["text"].as_str().unwrap();
    assert!(
        text.starts_with("[Result exceeded the 122880-byte result limit"),
        "{}",
        &text[..text.len().min(200)]
    );
    assert!(serde_json::to_vec(&preview).unwrap().len() <= 122_880);
    assert_eq!(mock.request_count(), 3);
}

#[tokio::test]
async fn response_stream_and_headers_are_bounded_and_config_can_tighten_budget() {
    harnx_core::require_nextest();
    let mock = recorder().await;
    let mut config = config(&mock);
    config.limits = DispatchLimits::with_host_payload_limit(64 * 1024).unwrap();
    let d = Dispatcher::new(payload_catalog(), config).unwrap();
    mock.enqueue(PlannedResponse::chunked(
        "200 OK",
        "text/plain",
        vec![vec![b'x'; 8000], vec![b'y'; 8000]],
    ));
    err(
        invoke(&d, "transfer", json!({})).await.unwrap_err(),
        "limit_exceeded",
    );
    mock.enqueue(PlannedResponse::empty(
        "200 OK",
        vec![("X-Filler", &"z".repeat(17 * 1024))],
    ));
    err(
        invoke(&d, "transfer", json!({})).await.unwrap_err(),
        "limit_exceeded",
    );
    err(
        invoke(&d, "transfer", text_input(&"z".repeat(25 * 1024)))
            .await
            .unwrap_err(),
        "limit_exceeded",
    );
    assert_eq!(mock.request_count(), 2);
}
