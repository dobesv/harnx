//! `ResultLimits` driven by `OutputPolicies`, against a real broker, real
//! attachment storage and the real `attachment_read` handler.

mod excerpt;
mod text_types;

use anyhow::{Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use harnx_attachment_tools::{handlers::attachment_read, ResultStyle};
use harnx_core::cid_url::{CidUrl, SessionRef};
use harnx_toolset_server::{
    output_policy::{OutputPolicies, ResultShape},
    result_limits::ResultLimits,
};
use serde_json::{json, Value};

use crate::common::{spawn_nats_server, NatsServerHandle, TOKEN};

fn len(value: &Value) -> usize {
    serde_json::to_vec(value).unwrap().len()
}

fn bounded(result: &Value, cap: usize) {
    assert!(len(result) <= cap, "{} > {cap}: {result}", len(result));
    serde_json::from_value::<rmcp::model::CallToolResult>(result.clone())
        .expect("valid MCP result");
}

fn session() -> SessionRef {
    SessionRef::new(Some("tests/agent".into()), "Abc123".into()).unwrap()
}

fn text(value: &str) -> Value {
    json!({"content": [{"type": "text", "text": value}]})
}

fn first_text(result: &Value) -> &str {
    result["content"][0]["text"].as_str().expect("text part")
}

fn not_error(result: &Value) {
    assert_ne!(result["isError"], true, "{result}");
}

/// The first `cid:media:` URL in `text`.
fn cid_in(text: &str) -> CidUrl {
    let start = text.find("cid:media:").expect("cid: URL in preview");
    let url: String = text[start..]
        .chars()
        .take_while(|c| !c.is_whitespace() && !matches!(c, '"' | ']'))
        .collect();
    CidUrl::parse(url.trim_end_matches('.')).expect("valid cid: URL")
}

fn limits(policies: OutputPolicies) -> ResultLimits {
    ResultLimits::from_policies(policies)
}

fn cap(max_bytes: usize) -> OutputPolicies {
    OutputPolicies::builder()
        .max_bytes(max_bytes)
        .build()
        .unwrap()
}

struct Broker {
    _server: NatsServerHandle,
    js: async_nats::jetstream::Context,
}

impl Broker {
    async fn start() -> Result<Option<Self>> {
        let Some(server) = spawn_nats_server().await? else {
            return Ok(None);
        };
        let client = async_nats::ConnectOptions::with_token(TOKEN.into())
            .connect(&server.url)
            .await?;
        Ok(Some(Self {
            _server: server,
            js: async_nats::jetstream::new(client),
        }))
    }

    fn limits(&self, policies: OutputPolicies) -> ResultLimits {
        limits(policies).with_storage(self.js.clone(), 1)
    }

    /// One oversized text result through the default policy with `max_bytes`.
    async fn bound_text(&self, max_bytes: usize, source: &str) -> Result<Value> {
        let result = self
            .limits(cap(max_bytes))
            .normalize(text(source), Some(&session()))
            .await?;
        bounded(&result, max_bytes);
        Ok(result)
    }

    async fn stored(&self, url: &CidUrl) -> Result<(Vec<u8>, String)> {
        let store = self
            .js
            .get_object_store(harnx_blob_store::ATTACHMENTS_BUCKET)
            .await?;
        harnx_blob_store::get_media(&store, url)
            .await?
            .context("stored original missing")
    }

    /// How many attachments the broker holds.
    async fn stored_count(&self) -> Result<usize> {
        use futures_util::StreamExt;
        let store = self
            .js
            .get_object_store(harnx_blob_store::ATTACHMENTS_BUCKET)
            .await?;
        let mut list = store.list().await?;
        let mut count = 0;
        while let Some(entry) = list.next().await {
            entry?;
            count += 1;
        }
        Ok(count)
    }

    /// Script-style `attachment_read`; returns its structured fields.
    async fn read(&self, url: &CidUrl, mut args: Value) -> Result<Value> {
        args["url"] = url.to_string().into();
        let result =
            attachment_read(&self.js, serde_json::from_value(args)?, ResultStyle::Script).await?;
        let result = serde_json::to_value(result)?;
        assert_ne!(result["isError"], true, "{result}");
        Ok(result["structuredContent"].clone())
    }
}

#[tokio::test]
async fn oversized_json_part_is_stored_as_json_and_readable_back() -> Result<()> {
    let Some(broker) = Broker::start().await? else {
        return Ok(());
    };
    let items: Vec<Value> = (0..300)
        .map(|n| json!({"id": n, "name": format!("item {n}")}))
        .collect();
    let source = serde_json::to_string_pretty(&json!({"items": items, "meta": {"k": "v"}}))?;
    let result = broker
        .limits(cap(4096))
        .normalize_tool("search", text(&source), Some(&session()))
        .await?;
    bounded(&result, 4096);
    not_error(&result);
    let preview = first_text(&result);
    let url = cid_in(preview);
    let (bytes, mime) = broker.stored(&url).await?;
    assert_eq!(
        (bytes, mime.as_str()),
        (source.clone().into_bytes(), "application/json")
    );

    #[cfg(feature = "structured-preview")]
    {
        // Select one item by the ID the preview advertised.
        let row = preview
            .lines()
            .find(|line| line.contains(" \"/items/3\" "))
            .unwrap_or_else(|| panic!("no /items/3 row: {preview}"));
        let id = row.split_whitespace().next().unwrap();
        assert!(id.starts_with("v3-"), "{row}");
        let selected = broker.read(&url, json!({"select": id})).await?;
        let selected = selected["text"].as_str().unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(selected)?,
            json!({"id": 3, "name": "item 3"})
        );
        assert!(source.contains(selected), "{selected}");
    }
    #[cfg(not(feature = "structured-preview"))]
    {
        assert!(!preview.contains("v3-"), "{preview}");
        assert!(
            preview.contains("omitted; read them with attachment_read"),
            "{preview}"
        );
    }
    Ok(())
}

#[cfg(feature = "structured-preview")]
#[tokio::test]
async fn markdown_part_previews_its_heading_outline() -> Result<()> {
    let Some(broker) = Broker::start().await? else {
        return Ok(());
    };
    let mut source = String::from("# Guide\nintro\n");
    for n in 0..40 {
        source.push_str(&format!("## Section {n}\n{}\n", "words ".repeat(40)));
    }
    let result = broker.bound_text(4096, &source).await?;
    let preview = first_text(&result);
    assert!(preview.contains("Guide > Section 0"), "{preview}");
    let url = cid_in(preview);
    assert_eq!(broker.stored(&url).await?.1, "text/markdown");
    let selected = broker
        .read(&url, json!({"select": "Guide > Section 1"}))
        .await?;
    assert!(selected["text"]
        .as_str()
        .unwrap()
        .starts_with("## Section 1\n"));
    Ok(())
}

#[tokio::test]
async fn plain_text_gets_head_tail_and_byte_ranges_read_back() -> Result<()> {
    let Some(broker) = Broker::start().await? else {
        return Ok(());
    };
    let source: String = (0..2000)
        .map(|n| format!("line {n} of plain words\n"))
        .collect();
    let result = broker.bound_text(2048, &source).await?;
    not_error(&result);
    let preview = first_text(&result);
    assert!(preview.contains("line 0 of plain words"), "{preview}");
    assert!(preview.contains("line 1999 of plain words"), "{preview}");
    assert!(preview.contains("omitted"), "{preview}");
    let url = cid_in(preview);
    assert_eq!(
        broker.stored(&url).await?,
        (source.clone().into_bytes(), "text/plain".into())
    );
    let page = broker
        .read(&url, json!({"byte_offset": 5000, "byte_limit": 300}))
        .await?;
    assert_eq!(page["text"], source[5000..5300]);
    Ok(())
}

#[tokio::test]
async fn glob_override_changes_one_tool_and_inherits_the_rest() -> Result<()> {
    let policies = OutputPolicies::builder()
        .max_bytes(1024)
        .shape(ResultShape::Text)
        .tool_override("big_*=max_bytes:8192".parse().unwrap())
        .build()
        .unwrap();
    let limits = limits(policies);
    let original = text(&"x".repeat(3000));
    assert_eq!(
        limits
            .normalize_tool("big_dump", original.clone(), None)
            .await?,
        original
    );
    let other = limits
        .normalize_tool("small", original.clone(), None)
        .await?;
    bounded(&other, 1024);
    assert_ne!(other, original);
    let inherited = limits.policies().for_tool("big_dump");
    assert_eq!(
        (inherited.max_bytes, inherited.shape),
        (8192, ResultShape::Text)
    );
    Ok(())
}

#[tokio::test]
async fn no_session_gives_a_bounded_preview_and_keeps_upstream_status() -> Result<()> {
    let limits = limits(cap(1024));
    let result = limits.normalize(text(&"x".repeat(3000)), None).await?;
    bounded(&result, 1024);
    not_error(&result);
    assert!(
        first_text(&result).contains("original not retained"),
        "{result}"
    );
    assert!(!result.to_string().contains("cid:"));

    let mut failed = text(&"y".repeat(3000));
    failed["isError"] = true.into();
    let result = limits.normalize(failed, None).await?;
    bounded(&result, 1024);
    assert_eq!(result["isError"], true);
    Ok(())
}

#[tokio::test]
async fn retain_false_does_not_store() -> Result<()> {
    let Some(broker) = Broker::start().await? else {
        return Ok(());
    };
    let policies = OutputPolicies::builder()
        .max_bytes(1024)
        .retain(false)
        .build()
        .unwrap();
    let result = broker
        .limits(policies)
        .normalize(text(&"x".repeat(3000)), Some(&session()))
        .await?;
    bounded(&result, 1024);
    not_error(&result);
    assert!(first_text(&result).contains("original not retained"));
    assert!(broker
        .js
        .get_object_store(harnx_blob_store::ATTACHMENTS_BUCKET)
        .await
        .is_err());
    Ok(())
}

#[tokio::test]
async fn write_failure_degrades_to_an_unretained_preview() -> Result<()> {
    let Some(broker) = Broker::start().await? else {
        return Ok(());
    };
    let limits = broker.limits(cap(1024));
    let stored = limits
        .normalize(text(&"x".repeat(3000)), Some(&session()))
        .await?;
    assert!(first_text(&stored).contains("cid:media:"), "{stored}");
    broker.js.delete_stream("OBJ_harnx_attachments").await?;
    let result = limits
        .normalize(text(&"different ".repeat(300)), Some(&session()))
        .await?;
    bounded(&result, 1024);
    not_error(&result);
    assert!(
        first_text(&result).contains("original not retained"),
        "{result}"
    );
    assert!(!result.to_string().contains("cid:"));
    Ok(())
}

#[tokio::test]
async fn bucket_open_failure_degrades_to_an_unretained_preview() -> Result<()> {
    let Some(broker) = Broker::start().await? else {
        return Ok(());
    };
    let client = async_nats::ConnectOptions::with_token(TOKEN.into())
        .connect(&broker._server.url)
        .await?;
    // A connected broker with no responder for this JetStream API prefix.
    let mut unavailable = async_nats::jetstream::with_prefix(client, "UNAVAILABLE.API");
    unavailable.set_timeout(std::time::Duration::from_millis(100));
    let limits = limits(cap(1024)).with_storage(unavailable, 1);
    let small = text("unchanged");
    assert_eq!(
        limits.normalize(small.clone(), Some(&session())).await?,
        small
    );
    let result = limits
        .normalize(text(&"x".repeat(3000)), Some(&session()))
        .await?;
    bounded(&result, 1024);
    not_error(&result);
    assert!(
        first_text(&result).contains("original not retained"),
        "{result}"
    );
    Ok(())
}

#[tokio::test]
async fn structured_only_overflow_becomes_text_with_upstream_status() -> Result<()> {
    let Some(broker) = Broker::start().await? else {
        return Ok(());
    };
    let rows: Vec<Value> = (0..200).map(|n| json!({"row": n})).collect();
    let limits = broker.limits(cap(1024));
    for upstream_error in [false, true] {
        let original = json!({
            "content": [{"type": "text", "text": "ok"}],
            "structuredContent": {"rows": rows},
            "isError": upstream_error,
        });
        let result = limits.normalize(original.clone(), Some(&session())).await?;
        bounded(&result, 1024);
        assert_eq!(result["isError"], upstream_error, "{result}");
        assert!(result.get("structuredContent").is_none(), "{result}");
        let summary = first_text(&result);
        assert!(summary.contains("structuredContent"), "{summary}");
        let url = cid_in(summary);
        assert_eq!(
            broker.stored(&url).await?,
            (serde_json::to_vec(&original)?, "application/json".into())
        );
    }
    Ok(())
}

fn ndjson_rows(count: usize) -> String {
    (0..count)
        .map(|n| format!("{{\"id\":{n},\"name\":\"row {n}\"}}\n"))
        .collect()
}

#[tokio::test]
async fn ndjson_hint_works_with_grep_and_line_ranges() -> Result<()> {
    let Some(broker) = Broker::start().await? else {
        return Ok(());
    };
    let result = broker.bound_text(2048, &ndjson_rows(500)).await?;
    let preview = first_text(&result);
    assert!(preview.contains("grep"), "{preview}");
    let url = cid_in(preview);
    let mime = broker.stored(&url).await?.1;
    #[cfg(feature = "structured-preview")]
    assert_eq!(mime, "application/x-ndjson");
    #[cfg(not(feature = "structured-preview"))]
    assert_eq!(mime, "text/plain");
    let grep = broker.read(&url, json!({"grep": "\"id\":77,"})).await?;
    assert!(
        grep["text"]
            .as_str()
            .unwrap()
            .contains("{\"id\":77,\"name\":\"row 77\"}"),
        "{grep}"
    );
    let line = broker.read(&url, json!({"offset": 78, "limit": 1})).await?;
    assert_eq!(line["text"], "{\"id\":77,\"name\":\"row 77\"}\n");
    Ok(())
}

#[tokio::test]
async fn raw_shape_stores_text_without_preview_and_reads_byte_ranges() -> Result<()> {
    let Some(broker) = Broker::start().await? else {
        return Ok(());
    };
    let policies = OutputPolicies::builder()
        .max_bytes(1024)
        .shape(ResultShape::Raw)
        .build()
        .unwrap();
    let limits = broker.limits(policies);
    let source = "{\"raw\": true} ".repeat(400);
    let result = limits.normalize(text(&source), Some(&session())).await?;
    bounded(&result, 1024);
    not_error(&result);
    let notice = first_text(&result);
    assert!(!notice.contains("\"raw\": true"), "{notice}");
    assert!(notice.contains("byte_offset"), "{notice}");
    assert!(!notice.contains("select"), "{notice}");
    let url = cid_in(notice);
    assert_eq!(broker.stored(&url).await?.1, "text/plain");
    let page = broker
        .read(&url, json!({"byte_offset": 100, "byte_limit": 200}))
        .await?;
    assert_eq!(page["text"], source[100..300]);

    // Non-UTF-8 bytes: octet-stream, readable only from a script's /attachments.
    let blob = vec![0xffu8; 4000];
    let original = json!({"content": [{"type": "resource", "resource": {"uri": "file:///blob", "blob": STANDARD.encode(&blob), "mimeType": "image/png"}}]});
    let result = limits.normalize(original, Some(&session())).await?;
    bounded(&result, 1024);
    let link = &result["content"][0];
    assert_eq!(link["type"], "resource_link");
    assert_eq!(link["mimeType"], "application/octet-stream");
    let description = link["description"].as_str().unwrap();
    assert!(
        description.contains("/attachments/cid:media:"),
        "{description}"
    );
    let url = CidUrl::parse(link["uri"].as_str().unwrap())?;
    assert_eq!(
        broker.stored(&url).await?,
        (blob, "application/octet-stream".into())
    );
    Ok(())
}

#[tokio::test]
async fn serialized_results_never_exceed_max_bytes() -> Result<()> {
    let Some(broker) = Broker::start().await? else {
        return Ok(());
    };
    let escaped = "\"\\\n\u{0001}👋".repeat(2000);
    let json_doc = serde_json::to_string(&json!({"a": vec!["\"quoted\"\n"; 2000]}))?;
    let many = json!({"content": vec![json!({"type": "text", "text": "x".repeat(100)}); 200], "_meta": {"kept": true}});
    let mut structured = text("small");
    structured["structuredContent"] = json!({"data": "\"".repeat(5000)});
    let mut annotated = text(&"z".repeat(5000));
    annotated["content"][0]["annotations"] = json!({"big": "a".repeat(3000)});
    let inputs = [text(&escaped), text(&json_doc), many, structured, annotated];
    for max_bytes in [1024, 1500, 4096] {
        for shape in [
            ResultShape::Auto,
            ResultShape::Json,
            ResultShape::Markdown,
            ResultShape::Raw,
        ] {
            let policies = OutputPolicies::builder()
                .max_bytes(max_bytes)
                .shape(shape)
                .build()
                .unwrap();
            let stored = broker.limits(policies.clone());
            let unstored = limits(policies);
            for input in &inputs {
                for session in [Some(session()), None] {
                    let result = stored.normalize(input.clone(), session.as_ref()).await?;
                    bounded(&result, max_bytes);
                    not_error(&result);
                }
                bounded(&unstored.normalize(input.clone(), None).await?, max_bytes);
            }
        }
    }
    Ok(())
}

#[tokio::test]
async fn heavily_escaped_text_still_gets_a_preview() -> Result<()> {
    let Some(broker) = Broker::start().await? else {
        return Ok(());
    };
    for max_bytes in [1024, 4096] {
        let escaped = text(&"\"\\\n\u{0001}👋".repeat(max_bytes));
        for limits in [broker.limits(cap(max_bytes)), limits(cap(max_bytes))] {
            let result = limits.normalize(escaped.clone(), Some(&session())).await?;
            bounded(&result, max_bytes);
            assert!(first_text(&result).contains('👋'), "{result}");
        }
    }
    Ok(())
}

/// Every `cid:media:` URL in `result`'s text fields.
fn cids_in(result: &Value) -> Vec<CidUrl> {
    fn texts<'a>(value: &'a Value, out: &mut Vec<&'a str>) {
        match value {
            Value::String(text) => out.push(text),
            Value::Array(items) => items.iter().for_each(|item| texts(item, out)),
            Value::Object(fields) => fields.values().for_each(|field| texts(field, out)),
            _ => {}
        }
    }
    let mut found = Vec::new();
    texts(result, &mut found);
    found
        .into_iter()
        .flat_map(|text| {
            text.match_indices("cid:media:")
                .map(|(start, _)| cid_in(&text[start..]))
        })
        .collect()
}

#[tokio::test]
async fn user_only_content_reaches_neither_preview_nor_retained_copy() -> Result<()> {
    let Some(broker) = Broker::start().await? else {
        return Ok(());
    };
    let surface = json!({
        "type": "resource",
        "annotations": {"audience": ["user", "assistant"]},
        "resource": {"uri": "a2ui://s", "mimeType": "application/a2ui+json",
                     "text": format!("{{\"PRIVATE_SURFACE\":\"{}\"}}", "s".repeat(5000))},
    });
    let note =
        |text: String| json!({"type": "text", "text": text, "annotations": {"audience": ["user"]}});
    let visible = |text: String| json!({"type": "text", "text": text});
    let cases = [
        // Small user-only parts beside many fitting parts: the aggregate summary.
        json!({"content": [visible("row\n".repeat(300)), visible("row\n".repeat(300)),
                           note("PRIVATE_NOTE".into()), surface.clone()]}),
        // An oversized user-only part: never previewed or retained on its own.
        json!({"content": [visible("ok".into()), note(format!("PRIVATE_NOTE {}", "n".repeat(5000)))]}),
        // An oversized A2UI surface beside an oversized visible part.
        json!({"content": [visible("row\n".repeat(2000)), surface]}),
    ];
    for original in cases {
        for retain in [true, false] {
            let policies = OutputPolicies::builder()
                .max_bytes(2048)
                .retain(retain)
                .build()
                .map_err(anyhow::Error::msg)?;
            let result = broker
                .limits(policies)
                .normalize(original.clone(), Some(&session()))
                .await?;
            bounded(&result, 2048);
            assert!(!result.to_string().contains("PRIVATE_"), "{result}");
            for url in cids_in(&result) {
                let (bytes, _) = broker.stored(&url).await?;
                let stored = String::from_utf8(bytes)?;
                assert!(
                    !stored.contains("PRIVATE_"),
                    "{url} retained user-only content"
                );
            }
            assert_eq!(cids_in(&result).is_empty(), !retain, "{result}");
        }
    }
    // An oversized visible part before an oversized user-only one: the
    // aggregate summary takes over before anything is uploaded for the
    // visible part, so its summary's original is the only new attachment.
    let before = broker.stored_count().await?;
    let original = json!({"content": [visible("unseen row\n".repeat(2000)),
                                      note(format!("PRIVATE_NOTE {}", "n".repeat(5000)))]});
    let result = broker
        .limits(cap(2048))
        .normalize(original, Some(&session()))
        .await?;
    bounded(&result, 2048);
    let urls: std::collections::HashSet<_> =
        cids_in(&result).iter().map(ToString::to_string).collect();
    assert_eq!(urls.len(), 1, "{result}");
    assert_eq!(broker.stored_count().await? - before, 1, "orphaned upload");
    // The same when a later part's notice can't fit its share of the budget
    // (here a large `_meta` kept on the replacement).
    let before = broker.stored_count().await?;
    let mut crowded = visible(format!("other row\n{}", "o".repeat(5000)));
    crowded["_meta"] = json!({"pad": "m".repeat(1500)});
    let original = json!({"content": [visible("unseen row\n".repeat(2000)), crowded]});
    let result = broker
        .limits(cap(2048))
        .normalize(original, Some(&session()))
        .await?;
    bounded(&result, 2048);
    let urls: std::collections::HashSet<_> =
        cids_in(&result).iter().map(ToString::to_string).collect();
    assert_eq!(urls.len(), 1, "{result}");
    assert_eq!(broker.stored_count().await? - before, 1, "orphaned upload");
    // A small user-only part beside an oversized visible part stays as it
    // was, annotation included: the limits leave it to the engine, which
    // treats it as it would without limits (plain user-only text still
    // reaches the model there). Only the visible part is previewed and kept.
    let original = json!({"content": [visible("row\n".repeat(2000)), note("PRIVATE_NOTE".into())]});
    let result = broker
        .limits(
            OutputPolicies::builder()
                .max_bytes(2048)
                .build()
                .map_err(anyhow::Error::msg)?,
        )
        .normalize(original.clone(), Some(&session()))
        .await?;
    bounded(&result, 2048);
    assert_eq!(result["content"][1], original["content"][1], "{result}");
    assert!(
        !result["content"][0].to_string().contains("PRIVATE_"),
        "{result}"
    );
    let urls = cids_in(&result);
    assert!(!urls.is_empty(), "{result}");
    for url in urls {
        let (bytes, _) = broker.stored(&url).await?;
        assert!(!String::from_utf8(bytes)?.contains("PRIVATE_"), "{url}");
    }
    Ok(())
}
