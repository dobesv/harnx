use super::*;
use crate::message_patches::MessagePatches;
use crate::native::toolset::transport::{patched_result, serialize_result};
use crate::native::upstream_auth::StaticHeaderAuth;
use crate::UpstreamAuth as _;
use clap::Parser;
use reqwest::header::{HeaderName, HeaderValue};
use serde_json::json;

const SECRET: &str = "json-redaction-secret-7c2e";

/// Bearer [`SECRET`] plus extra `--header` values, each one a secret.
fn auth_with_headers(values: &[&str]) -> StaticHeaderAuth {
    let custom = values
        .iter()
        .enumerate()
        .map(|(index, value)| {
            (
                HeaderName::from_bytes(format!("x-extra-{index}").as_bytes()).expect("name"),
                HeaderValue::from_str(value).expect("value"),
            )
        })
        .collect();
    StaticHeaderAuth::new(Some(SECRET), custom).expect("valid bearer")
}

fn marker(auth: &StaticHeaderAuth) -> String {
    auth.redact(SECRET).into_owned()
}

fn keys(value: &Value) -> Vec<&str> {
    value
        .as_object()
        .expect("object")
        .keys()
        .map(String::as_str)
        .collect()
}

/// A result whose protocol keys contain the short header value `ie`
/// (`audience`, `client` inside the provider's own maps).
fn mixed_audience_result() -> rmcp::model::CallToolResult {
    serde_json::from_value(json!({
        "content": [
            {"type": "text", "text": "for the model", "annotations": {"audience": ["assistant"]}},
            {"type": "text", "text": "for you", "annotations": {"audience": ["user"]}}
        ],
        "isError": true,
        "structuredContent": {"client": 1},
        "_meta": {"region": "ie", (SECRET): "echo"}
    }))
    .expect("tool result")
}

fn assert_protocol_keys_intact(value: &Value) {
    assert_eq!(
        keys(value),
        ["content", "structuredContent", "isError", "_meta"]
    );
    assert_eq!(value["isError"], json!(true));
    assert_eq!(
        value["content"][0]["annotations"]["audience"],
        json!(["assistant"])
    );
    assert_eq!(
        harnx_core::tool::extract_user_display_text(value).as_deref(),
        Some("for you"),
        "assistant-only text must stay hidden from the user: {value}"
    );
}

/// A short `--header` value that is a substring of protocol keys renames
/// none of them; only the provider's open maps get key redaction.
#[test]
fn protocol_keys_survive_a_short_header_value() {
    harnx_core::require_nextest();
    let auth = auth_with_headers(&["ie"]);
    let value = serialize_result(mixed_audience_result(), &auth).expect("serializable");
    assert_protocol_keys_intact(&value);
    assert_eq!(keys(&value["structuredContent"]), ["cl[redacted]nt"]);
    assert_eq!(keys(&value["_meta"]), ["region", marker(&auth).as_str()]);
    assert_eq!(value["_meta"]["region"], json!("[redacted]"));
}

/// Keys are redacted in `structuredContent` and in every `_meta`, at any
/// depth, including a content block's own `_meta`.
#[test]
fn serialized_result_redacts_credentials_in_provider_keys() {
    harnx_core::require_nextest();
    let auth = auth_with_headers(&[]);
    let result: rmcp::model::CallToolResult = serde_json::from_value(json!({
        "content": [{"type": "text", "text": "ok", "_meta": {(SECRET): 1}}],
        "structuredContent": {"nested": [{(format!("k-{SECRET}")): 1}]},
        "_meta": {"trace": "t-1", (SECRET): {"echo": SECRET}}
    }))
    .expect("tool result");
    let value = serialize_result(result, &auth).expect("serializable");
    assert!(!value.to_string().contains(SECRET), "{value}");
    let marker = marker(&auth);
    assert_eq!(value["_meta"]["trace"], json!("t-1"));
    assert_eq!(value["_meta"][&marker], json!({"echo": marker}));
    assert_eq!(value["content"][0]["_meta"][&marker], json!(1));
    assert_eq!(
        value["structuredContent"]["nested"][0][&format!("k-{marker}")],
        json!(1)
    );
}

/// With `--tool-result-patch` the result is redacted, patched and redacted
/// again. The first pass's names are stable in the second, a key the patch
/// adds is redacted, and protocol keys survive both passes.
#[test]
fn two_pass_patch_path_redacts_keys_once_and_keeps_protocol_keys() {
    harnx_core::require_nextest();
    let auth = auth_with_headers(&["ie"]);
    let patch = format!(r#"._meta = (._meta + {{"added-{SECRET}": 2}})"#);
    let cli = crate::cli::Cli::parse_from([
        "harnx-mcp-remote",
        "--url",
        "http://127.0.0.1:1/mcp",
        "--tool-result-patch",
        &patch,
    ]);
    let patches = MessagePatches::from_flags(&cli).expect("patch compiles");
    let value =
        patched_result(mixed_audience_result(), &auth, &patches, "remote").expect("patched");
    assert!(!value.to_string().contains(SECRET), "{value}");
    assert_protocol_keys_intact(&value);
    let marker = marker(&auth);
    assert_eq!(
        keys(&value["_meta"]),
        [
            "region",
            marker.as_str(),
            format!("added-{marker}").as_str()
        ]
    );
}

/// Keys without a credential keep their name and order. Two credential
/// keys that redact to the same text, and a redacted key that matches an
/// existing plain key, each take a suffix instead of overwriting it.
#[test]
fn redacted_key_collisions_keep_every_entry() {
    harnx_core::require_nextest();
    const HEADER_VALUE: &str = "native-header-secret-90ac";
    let auth = auth_with_headers(&[HEADER_VALUE]);
    let marker = marker(&auth);
    let mut value = json!({"_meta": {
        (SECRET): "bearer",
        "plain": "kept",
        (HEADER_VALUE): "header",
        (marker.clone()): "existing"
    }});
    redact_value(&mut value, &auth);
    assert!(!value.to_string().contains(SECRET), "{value}");
    assert!(!value.to_string().contains(HEADER_VALUE), "{value}");
    let entries: Vec<(&str, &Value)> = value["_meta"]
        .as_object()
        .expect("object")
        .iter()
        .map(|(key, item)| (key.as_str(), item))
        .collect();
    assert_eq!(
        entries,
        [
            (format!("{marker}#2").as_str(), &json!("bearer")),
            ("plain", &json!("kept")),
            (format!("{marker}#3").as_str(), &json!("header")),
            (marker.as_str(), &json!("existing")),
        ]
    );
}

/// A suffixed name is itself checked: when `[redacted]#2` is a configured
/// value, the collision skips to `#3` instead of emitting it.
#[test]
fn collision_suffix_never_spells_a_configured_value() {
    harnx_core::require_nextest();
    let spelled = "[redacted]#2";
    let auth = auth_with_headers(&[spelled]);
    let mut value = json!({"_meta": {"[redacted]": "existing", (SECRET): "bearer"}});
    redact_value(&mut value, &auth);
    assert_eq!(keys(&value["_meta"]), ["[redacted]", "[redacted]#3"]);
    assert!(!value.to_string().contains(spelled), "{value}");
}

/// When every candidate spelling is taken the entry is dropped after a
/// bounded search, never emitted under a credential-bearing name.
#[test]
fn exhausted_collision_search_drops_the_entry() {
    harnx_core::require_nextest();
    let auth = auth_with_headers(&[]);
    let marker = marker(&auth);
    let mut meta = Map::new();
    meta.insert(marker.clone(), json!(0));
    for suffix in 2..2 + MAX_SUFFIX_ATTEMPTS {
        meta.insert(format!("{marker}#{suffix}"), json!(suffix));
    }
    let plain = meta.len();
    meta.insert(SECRET.to_owned(), json!("dropped"));
    let mut value = json!({"_meta": meta});
    redact_value(&mut value, &auth);
    assert_eq!(value["_meta"].as_object().expect("object").len(), plain);
    assert!(!value.to_string().contains(SECRET), "{value}");
    assert!(!value.to_string().contains("dropped"), "{value}");
}

/// Secret-free objects come back untouched, order included.
#[test]
fn secret_free_keys_are_unchanged() {
    harnx_core::require_nextest();
    let auth = auth_with_headers(&[]);
    let original = json!({"_meta": {"z": 1, "a": {"y": [1, {"b": "x"}]}, "m": null}});
    let mut value = original.clone();
    redact_value(&mut value, &auth);
    assert_eq!(value, original);
    assert_eq!(keys(&value["_meta"]), ["z", "a", "m"]);
}

/// Collects this crate's warnings. nextest runs each test in its own
/// process, so installing it as the global logger is safe.
struct Warnings(std::sync::Mutex<Vec<String>>);

impl log::Log for Warnings {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.level() <= log::Level::Warn && metadata.target().starts_with("harnx_mcp_remote")
    }

    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            self.0.lock().unwrap().push(record.args().to_string());
        }
    }

    fn flush(&self) {}
}

static WARNINGS: Warnings = Warnings(std::sync::Mutex::new(Vec::new()));

/// An open map whose credential-named entry can't be given a safe name.
fn exhausted_map(marker: &str) -> Map<String, Value> {
    let mut map = Map::new();
    map.insert(marker.to_owned(), json!(0));
    for suffix in 2..2 + MAX_SUFFIX_ATTEMPTS {
        map.insert(format!("{marker}#{suffix}"), json!(suffix));
    }
    map.insert(SECRET.to_owned(), json!("dropped"));
    map
}

/// Entries dropped from several maps in one result, nested included, are
/// reported by a single warning with the total count.
#[test]
fn dropped_entries_are_reported_once_per_result() {
    harnx_core::require_nextest();
    log::set_logger(&WARNINGS).expect("nextest isolates the logger per test");
    log::set_max_level(log::LevelFilter::Warn);
    let auth = auth_with_headers(&[]);
    let marker = marker(&auth);
    let mut meta = exhausted_map(&marker);
    meta.insert("nested".to_owned(), Value::Object(exhausted_map(&marker)));
    let mut value = json!({
        "_meta": meta,
        "structuredContent": {"inner": exhausted_map(&marker)},
    });
    redact_value(&mut value, &auth);
    assert!(!value.to_string().contains(SECRET), "{value}");
    let warnings = WARNINGS.0.lock().unwrap().clone();
    assert_eq!(
        warnings,
        ["dropped 3 tool result metadata entries whose redacted names stayed unsafe"]
    );
}
