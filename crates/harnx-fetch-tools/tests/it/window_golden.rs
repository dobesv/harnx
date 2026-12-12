//! Script bytes remain pinned; model windows now disclose omissions and obey policy.

use std::fmt::Write as _;

use harnx_fetch_tools::FetchToolset;
use harnx_toolset::{
    SessionRef, ToolInvocation, ToolInvocationContext, Toolset as _, CAPABILITY_STRUCTURED_RESULT,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// Script-style results for the same calls plus one without any window;
/// the script contract doesn't change with output policies at all.
const SCRIPT_GOLDEN: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/window_golden_script.txt"
);

/// About 900 KB once pretty-printed, so every default limit cuts it.
fn json_body() -> String {
    let items: Vec<Value> = (0..6_000)
        .map(|id| {
            json!({
                "id": id,
                "name": format!("item-{id:05}"),
                "tags": ["alpha", "beta"],
                "note": format!("note {id} {}", "n".repeat(30)),
            })
        })
        .collect();
    json!({"items": items}).to_string()
}

/// Several thousand lines of HTML, Markdown and text, so line limits cut it.
fn html_body() -> String {
    let mut html = String::from("<html><head><title>Golden</title></head><body>\n");
    for section in 0..3_000 {
        let _ = writeln!(
            html,
            "<h2>Section {section}</h2>\n<p>Paragraph {section} with <b>bold</b> words and \"quotes\".</p>"
        );
    }
    html.push_str("</body></html>\n");
    html
}

const WINDOWS: &[&str] = &[
    r#"{"max_length": 1500}"#,
    r#"{"max_length": 0}"#,
    r#"{"start_index": 777}"#,
    r#"{"head_lines": 7}"#,
    r#"{"tail_lines": 9}"#,
    r#"{"max_output_bytes": 4096}"#,
    r#"{"start_index": 100, "max_length": 300}"#,
    r#"{"head_lines": 3, "tail_lines": 2, "max_output_bytes": 100000}"#,
];

const TOOLS: &[(&str, &str)] = &[
    ("fetch_json", "/data.json"),
    ("fetch_html", "/page.html"),
    ("fetch_markdown", "/page.html"),
    ("fetch_txt", "/page.html"),
];

async fn serve() -> MockServer {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/data.json"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(json_body(), "application/json"))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/page.html"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(html_body(), "text/html"))
        .mount(&mock)
        .await;
    mock
}

/// A call from a session, which is when the policy could retain.
async fn call(toolset: &FetchToolset, tool: &str, args: Value, script: bool) -> Value {
    let mut context = ToolInvocationContext {
        invoking_session: Some(SessionRef {
            agent: Some("pantheon/tester".into()),
            session_id: "gold01".into(),
        }),
        ..Default::default()
    };
    if script {
        context
            .capabilities
            .insert(CAPABILITY_STRUCTURED_RESULT.to_string());
    }
    toolset
        .invoke_with_context(ToolInvocation {
            tool: tool.to_owned(),
            args,
            context,
            cancel: CancellationToken::new(),
        })
        .await
        .unwrap()
}

fn digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .fold(String::new(), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

/// One golden line per tool and window: the serialized result's length and
/// digest, with the mock server's random address replaced.
async fn golden_lines(windows: &[&str], script: bool) -> String {
    let mock = serve().await;
    let toolset = FetchToolset::with_allow_private_ip(true);
    let mut lines = String::new();
    for (tool, path) in TOOLS {
        for window in windows {
            let mut args: Value = serde_json::from_str(window).unwrap();
            args["url"] = json!(format!("{}{path}", mock.uri()));
            let result = call(&toolset, tool, args, script).await;
            let serialized = serde_json::to_string(&result)
                .unwrap()
                .replace(&mock.uri(), "http://mock");
            let _ = writeln!(
                lines,
                "{tool} {window} {} {}",
                serialized.len(),
                digest(serialized.as_bytes())
            );
        }
    }
    lines
}

#[tokio::test]
async fn model_windows_disclose_omission_and_stay_bounded() {
    let mock = serve().await;
    let toolset = FetchToolset::with_allow_private_ip(true);
    for (tool, path) in TOOLS {
        for window in WINDOWS {
            let mut args: Value = serde_json::from_str(window).unwrap();
            args["url"] = json!(format!("{}{path}", mock.uri()));
            let result = call(&toolset, tool, args, false).await;
            assert!(
                serde_json::to_vec(&result).unwrap().len() <= 131_072,
                "{tool} {window}"
            );
            let text = result["content"][0]["text"].as_str().unwrap();
            assert!(
                text.contains("Selection omitted source content"),
                "{tool} {window}: {text}"
            );
            assert!(text.contains("original not retained"));
            assert!(!text.contains("cid:"));
        }
    }
}

#[tokio::test]
async fn script_results_keep_todays_output_byte_for_byte() {
    let windows: Vec<&str> = std::iter::once("{}")
        .chain(WINDOWS.iter().copied())
        .collect();
    let actual = golden_lines(&windows, true).await;
    let expected = std::fs::read_to_string(SCRIPT_GOLDEN).expect("golden file");
    assert_eq!(actual, expected);
}
