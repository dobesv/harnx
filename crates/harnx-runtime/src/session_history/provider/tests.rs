use super::*;
use crate::config::{Config, ConfigLock, NatsRouting};
use crate::nats_session_log::{serialize_entry, NatsSessionLog};
use crate::nats_session_metadata::{SessionInitializer, SessionMetadata, SessionMetadataStore};
use crate::nats_test_common::NatsServerHandle;
use anyhow::Context;
use harnx_core::abort::create_abort_signal;
use harnx_core::message::{MessageContent, MessageRole};
use harnx_core::session::{Session, SessionLogEntry, ToolOutput};
mod navigation;
mod result;

fn seeded_message() -> SessionLogEntry {
    SessionLogEntry::Message {
        id: None,
        role: MessageRole::User,
        content: MessageContent::Text("seeded history".into()),
        timestamp: None,
        fence_token: None,
    }
}

/// A broker holding one session whose log is `entries`, and the provider
/// reading it as the active session.
async fn provider_with_history(
    entries: &[SessionLogEntry],
) -> anyhow::Result<(NatsServerHandle, SessionHistoryProvider)> {
    let broker = crate::nats_test_common::spawn_nats_server()
        .await?
        .context("nats-server required")?;
    let session = Session {
        id: "hist01".into(),
        ..Default::default()
    };
    let config = Config {
        nats_routing: NatsRouting::Cluster("history-test".into()),
        nats_servers: vec![serde_json::from_value(
            json!({"name": "history-test", "url": broker.url()}),
        )?],
        session: Some(session),
        ..Default::default()
    };
    let metadata = SessionMetadata::new(
        "hist01",
        SessionInitializer::inline("test", Default::default(), Default::default()),
    );
    let js = config.nats_jetstream("history-test").await?;
    let store = SessionMetadataStore::ensure(&js, 1).await?;
    store
        .create(&metadata)
        .await?
        .context("create test session")?;
    let log = NatsSessionLog::new_with_replicas(js, metadata.storage_key(), 1);
    for entry in entries {
        log.append_event_async(entry).await?;
    }
    let provider = SessionHistoryProvider::new(Arc::new(ConfigLock::new(config)));
    Ok((broker, provider))
}

async fn call(
    provider: &SessionHistoryProvider,
    arguments: Value,
    structured_result: bool,
) -> Result<ToolProviderOutput, ToolError> {
    provider
        .call_tool_with_progress(
            TOOL_NAME,
            arguments,
            ToolCallOrigin {
                structured_result,
                ..Default::default()
            },
            &create_abort_signal(),
            Arc::new(NoopToolProgress),
        )
        .await
}

/// The page a model call returns: the JSON in the result's one text block.
async fn page(provider: &SessionHistoryProvider, arguments: Value) -> anyhow::Result<Value> {
    let output = call(provider, arguments.clone(), false)
        .await
        .map_err(|_| anyhow::anyhow!("history read {arguments} failed"))?;
    let text = output.value["content"][0]["text"]
        .as_str()
        .context("text block")?;
    Ok(serde_json::from_str(text)?)
}

fn with_events(page: &Value, events: Value) -> Value {
    let mut page = page.clone();
    page["events"] = events;
    page
}

#[test]
fn declaration_lists_the_readers_parameters_flat() {
    let declaration = tool_declaration();
    assert_eq!(declaration.name, TOOL_NAME);
    let schema = serde_json::to_value(&declaration.parameters).expect("schema");
    let reader = session_read::read_object_schema();
    let properties = schema["properties"].as_object().expect("properties");
    for (name, property) in reader["properties"].as_object().expect("reader properties") {
        if matches!(name.as_str(), "entry_index" | "byte_offset" | "limit") {
            assert_eq!(properties[name]["type"], property["type"]);
            assert_eq!(properties[name]["minimum"], property["minimum"]);
            assert!(properties[name]["description"]
                .as_str()
                .unwrap()
                .contains(if name == "limit" { "lines" } else { "select" }));
        } else {
            assert_eq!(properties.get(name), Some(property), "{name}");
        }
    }
    let names: Vec<&str> = properties.keys().map(String::as_str).collect();
    assert_eq!(
        names,
        [
            "index_min",
            "index_max",
            "types",
            "tool_name",
            "text_regex",
            "limit",
            "head_lines",
            "tail_lines",
            "max_output_bytes",
            "entry_index",
            "byte_offset",
            "call_id",
            "jaq",
            "view",
            "select",
            "content_pointer",
            "section",
            "language",
            "offset",
            "max_depth",
            "grep",
            "context",
            "result_offset",
            "line_byte_offset",
        ]
    );
    assert_eq!(schema["additionalProperties"], false);
    // Strict mode and script flags both need scalars or arrays of scalars.
    for (name, property) in properties {
        let scalar = |kind: &Value| kind == "string" || kind == "integer";
        let plain = scalar(&property["type"])
            || (property["type"] == "array" && scalar(&property["items"]["type"]));
        assert!(plain, "{name} is not a scalar or an array of scalars");
    }
}

#[tokio::test]
async fn nats_history_provider_preserves_text_and_opts_into_structured_values() -> anyhow::Result<()>
{
    let (_broker, provider) = provider_with_history(&[seeded_message()]).await?;
    let whole = json!({
        "events": [{
            "index": 1,
            "type": "message",
            "text": serialize_entry(&seeded_message())?,
            "complete": true,
        }],
        "truncated": false,
        "next_index": null,
        "effective_index_max": 1,
        "scanned_through": 1,
        "continuation": null,
        "omitted_ranges": [],
    });
    for (args, payload) in [
        (json!({}), whole.clone()),
        (
            json!({"jaq": "{count: length}"}),
            with_events(&whole, json!({"count": 1})),
        ),
        (
            json!({"jaq": ".[0].type"}),
            with_events(&whole, json!("message")),
        ),
        (json!({"jaq": "null"}), with_events(&whole, Value::Null)),
    ] {
        let legacy = call(&provider, args.clone(), false)
            .await
            .ok()
            .expect("text result");
        let structured = call(&provider, args, true)
            .await
            .ok()
            .expect("structured result");
        assert_eq!(
            legacy.value,
            json!({"content": [{"type": "text", "text": payload.to_string()}]})
        );
        assert_eq!(structured.value["content"], legacy.value["content"]);
        assert_eq!(structured.value.get("structuredContent"), Some(&payload));
    }
    for arguments in [json!({"jaq": "["}), json!({"type": "message"})] {
        for structured_result in [false, true] {
            assert!(
                matches!(
                    call(&provider, arguments.clone(), structured_result).await,
                    Err(ToolError::Recoverable(_))
                ),
                "{arguments} must be a recoverable error"
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn nats_history_provider_bounds_a_large_log_and_reads_one_result_by_call_id(
) -> anyhow::Result<()> {
    let line = |label: &str, number: usize| format!("{label} result line {number:05}\n");
    let big = |label: &str| -> String { (0..8_000).map(|number| line(label, number)).collect() };
    let result = |id: &str, text: String| ToolOutput {
        id: Some(id.to_string()),
        name: "bash".to_string(),
        output: json!(text),
        markdown: None,
        content: Vec::new(),
        user_surfaces: Vec::new(),
        switch_agent: None,
    };
    let round = |results: Vec<ToolOutput>| SessionLogEntry::ToolResults {
        handoff_selection: None,
        results,
        timestamp: None,
    };
    let entries = [
        seeded_message(),
        round(vec![
            result("a1", big("first")),
            result("a2", big("second")),
        ]),
        round(vec![result("b1", big("third"))]),
    ];
    let stored: usize = entries
        .iter()
        .map(|entry| serialize_entry(entry).map(|text| text.len()))
        .sum::<anyhow::Result<usize>>()?;
    assert!(stored > 500_000, "the log must dwarf the page budget");
    let (_broker, provider) = provider_with_history(&entries).await?;

    let whole = page(&provider, json!({})).await?;
    assert!(whole.to_string().len() <= 131_072);
    assert_eq!(whole["truncated"], true);
    assert_eq!(whole["omitted_ranges"][0]["entry_index"], 2);

    let one = page(&provider, json!({"call_id": "a2", "index_min": 2})).await?;
    assert!(one.to_string().len() <= 131_072);
    assert_eq!(one["events"].as_array().map(Vec::len), Some(1));
    let preview = one["events"][0]["text"].as_str().context("preview")?;
    assert!(preview.contains("second result line 00000"), "{preview}");
    assert!(!preview.contains("first result line"), "{preview}");

    // The omitted middle of that one result, by the page's own range.
    let projected = serialize_entry(&round(vec![result("a2", big("second"))]))?;
    let omitted = &one["omitted_ranges"][0];
    let start = omitted["start"].as_u64().context("start")? as usize;
    let rest = page(
        &provider,
        json!({"entry_index": 2, "byte_offset": start, "call_id": "a2"}),
    )
    .await?;
    let text = rest["text"].as_str().context("continuation text")?;
    assert!(!text.is_empty());
    assert_eq!(text, &projected[start..start + text.len()]);
    assert_eq!(rest["total_bytes"], projected.len());
    Ok(())
}
