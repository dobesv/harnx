use super::*;
use crate::config::{Config, ConfigLock, NatsRouting};
use crate::nats_session_log::{serialize_entry, NatsSessionLog};
use crate::nats_session_metadata::{SessionInitializer, SessionMetadata, SessionMetadataStore};
use crate::nats_test_common::NatsServerHandle;
use anyhow::Context;
use harnx_core::abort::create_abort_signal;

use harnx_core::message::{Message, MessageContent, MessageRole};
use harnx_core::session::{ContextTokens, Session, SessionLogEntry, ToolOutput};
mod navigation;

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
    provider_with_session(entries, Session::default()).await
}

/// Like `provider_with_history`, with `session` (its id replaced) as the
/// active session, so a test can set its threshold and context usage.
async fn provider_with_session(
    entries: &[SessionLogEntry],
    session: Session,
) -> anyhow::Result<(NatsServerHandle, SessionHistoryProvider)> {
    let fixture = history_fixture(entries, session).await?;
    Ok((fixture.broker, fixture.provider))
}

/// A broker, the config naming it, the provider reading the active session
/// and that session's log, which a test can keep appending to.
struct HistoryFixture {
    broker: NatsServerHandle,
    config: crate::config::GlobalConfig,
    provider: SessionHistoryProvider,
    log: NatsSessionLog,
}

async fn history_fixture(
    entries: &[SessionLogEntry],
    session: Session,
) -> anyhow::Result<HistoryFixture> {
    let broker = crate::nats_test_common::spawn_nats_server()
        .await?
        .context("nats-server required")?;
    let session = Session {
        id: "hist01".into(),
        ..session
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
    let config = Arc::new(ConfigLock::new(config));
    let provider = SessionHistoryProvider::new(config.clone());
    Ok(HistoryFixture {
        broker,
        config,
        provider,
        log,
    })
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
fn declaration_folds_every_history_read_together() {
    assert_eq!(
        tool_declaration().coalesce,
        Some(harnx_core::tool::CoalesceRule::new(Vec::<String>::new()))
    );
}

#[test]
fn declaration_lists_the_readers_parameters_flat() {
    let declaration = tool_declaration();
    assert_eq!(declaration.name, TOOL_NAME);
    let schema = serde_json::to_value(&declaration.parameters).expect("schema");
    let reader = session_read::read_object_schema();
    let properties = schema["properties"].as_object().expect("properties");
    for (name, property) in reader["properties"].as_object().expect("reader properties") {
        if matches!(name.as_str(), "entry_index" | "byte_offset") {
            assert_eq!(properties[name]["type"], property["type"]);
            assert_eq!(properties[name]["minimum"], property["minimum"]);
            assert!(properties[name]["description"]
                .as_str()
                .unwrap()
                .contains("select"));
            if name == "byte_offset" {
                let description = properties[name]["description"].as_str().unwrap();
                assert!(description.contains("view=body"), "{description}");
            }
        } else if name == "limit" {
            // The schema advertises the reader's 1-500 bound, which every
            // view accepts; only the description names the body's larger cap.
            assert_eq!(properties[name]["type"], property["type"]);
            assert_eq!(properties[name]["minimum"], property["minimum"]);
            assert_eq!(properties[name]["maximum"], 500);
            let description = properties[name]["description"].as_str().unwrap();
            assert!(description.contains("1-500, default 100"), "{description}");
            assert!(description.contains("view=body"), "{description}");
            assert!(description.contains("up to 100000 lines"), "{description}");
        } else if name == "max_output_bytes" {
            // Same range; only the default and the headroom clamp differ.
            assert_eq!(properties[name]["type"], property["type"]);
            assert_eq!(properties[name]["minimum"], property["minimum"]);
            assert_eq!(properties[name]["maximum"], property["maximum"]);
            let description = properties[name]["description"].as_str().unwrap();
            assert!(description.contains("Default 32768"), "{description}");
            assert!(
                description.contains("compaction threshold"),
                "{description}"
            );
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
            "byte_limit",
            "open_round",
        ]
    );
    assert_eq!(
        properties["view"]["enum"],
        json!(["content", "outline", "body"])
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

/// `session_load` shares the reader's properties and keeps its own budget:
/// only the history tool's default changed.
#[test]
fn the_shared_reader_schema_and_default_are_unchanged() {
    let shared = session_read::read_properties();
    assert_eq!(
        shared["max_output_bytes"],
        json!({
            "type": "integer",
            "minimum": 1_024,
            "maximum": 307_200,
            "description": "Serialized budget of the whole read result, metadata included. Default 131072.",
        })
    );
    // The body view's overrides stay in the history tool's own schema.
    assert_eq!(
        shared["limit"],
        json!({
            "type": "integer",
            "minimum": 1,
            "maximum": 500,
            "description": "Maximum number of matched events per page. Default 100.",
        })
    );
    assert_eq!(
        shared["byte_offset"]["description"],
        "Zero-based UTF-8 byte offset into the selected event's canonical rendered text. \
         Off-range or mid-character offsets are rejected."
    );
    for history_only in [
        "grep",
        "context",
        "byte_limit",
        "open_round",
        "view",
        "offset",
    ] {
        assert!(shared.get(history_only).is_none(), "{history_only}");
    }
    assert_eq!(
        session_read::read_object_schema()["properties"],
        Value::Object(shared)
    );
    let resolved = session_read::ReadOptions::default()
        .resolve()
        .expect("default read");
    assert_eq!(resolved.max_output_bytes, 131_072);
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
        coalesce_key: None,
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
    for structured in [false, true] {
        let output = call(&provider, json!({}), structured)
            .await
            .map_err(|_| anyhow::anyhow!("default read failed"))?;
        assert!(output.value.to_string().len() <= 32_768);
    }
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

/// The provider reads the active session's threshold and usage: a session
/// past its threshold, by the provider's count for its model or by the
/// message estimate, gets the 4 KiB floor; a count from another model is
/// ignored and threshold 0 disables the clamp.
#[tokio::test]
async fn nats_history_provider_clamps_reads_to_the_sessions_headroom() -> anyhow::Result<()> {
    let dense = "\"\\\u{1}\né漢😀\t<>".repeat(20_000);
    let entries = [
        seeded_message(),
        SessionLogEntry::ToolResults {
            handoff_selection: None,
            results: vec![ToolOutput {
                id: Some("d1".into()),
                name: "bash".into(),
                output: json!(dense),
                markdown: None,
                content: Vec::new(),
                user_surfaces: Vec::new(),
                switch_agent: None,
                coalesce_key: None,
            }],
            timestamp: None,
        },
    ];
    let with = |threshold: usize, messages: &[String], counted: Option<(&str, usize)>| {
        let mut session = Session {
            compress_threshold: Some(threshold),
            ..Default::default()
        };
        session.messages = messages
            .iter()
            .map(|text| Message::new(MessageRole::User, MessageContent::Text(text.clone())))
            .collect();
        session.context_tokens = counted.map(|(model, tokens)| ContextTokens {
            model: if model.is_empty() {
                session.model().id()
            } else {
                model.to_string()
            },
            session_model: session.model().id(),
            tokens,
            message_estimate: session.model().total_tokens(&session.messages),
            request_estimate: 0,
        });
        session
    };
    let short = vec!["hello".to_string()];
    let long = vec!["word ".repeat(20_000)];
    let cases = [
        (
            "message estimate past threshold",
            with(1_000, &long, None),
            Some(4_096),
        ),
        (
            "provider count for the session model",
            with(150_000, &short, Some(("", 149_000))),
            Some(4_096),
        ),
        // Compaction keeps a count a fallback model made for this session
        // model, so the clamp does too.
        (
            "provider count from a fallback model",
            with(150_000, &short, Some(("other:model", 149_000))),
            Some(4_096),
        ),
        // A count made while the session ran another model is stale.
        (
            "provider count for another session model",
            {
                let mut session = with(150_000, &short, Some(("", 149_000)));
                if let Some(count) = session.context_tokens.as_mut() {
                    count.session_model = "other:model".into();
                }
                session
            },
            None,
        ),
        ("threshold 0", with(0, &long, Some(("", 10_000_000))), None),
    ];
    for (case, session, clamp) in cases {
        let (_broker, provider) = provider_with_session(&entries, session).await?;
        for structured in [false, true] {
            let output = call(&provider, json!({"max_output_bytes": 65_536}), structured)
                .await
                .map_err(|_| anyhow::anyhow!("{case}: read failed"))?;
            let size = output.value.to_string().len();
            let text = output.value["content"][0]["text"]
                .as_str()
                .context("text")?;
            let page: Value = serde_json::from_str(text)?;
            match clamp {
                Some(applied) => {
                    assert!(size <= applied, "{case}: {size}");
                    assert_eq!(
                        page["budget"],
                        json!({"requested": 65_536, "applied": applied, "reason": "context_headroom"}),
                        "{case}"
                    );
                }
                None => {
                    assert!(size <= 65_536, "{case}: {size}");
                    assert!(size > 8_192, "{case}: {size}");
                    assert!(page.get("budget").is_none(), "{case}");
                }
            }
        }
    }
    Ok(())
}

/// A legacy round whose id-less result for `a` comes after a system
/// message, so whether it pairs depends on the session's agent instructions.
fn round_split_by_a_system_message() -> Vec<SessionLogEntry> {
    vec![
        seeded_message(),
        SessionLogEntry::ToolCalls {
            text: String::new(),
            thought: None,
            calls: vec![harnx_core::tool::ToolCall::new(
                "bash".into(),
                json!({}),
                Some("a".into()),
                None,
            )],
            timestamp: None,
            fence_token: None,
        },
        SessionLogEntry::Message {
            id: None,
            role: MessageRole::System,
            content: MessageContent::Text("runtime note".into()),
            timestamp: None,
            fence_token: None,
        },
        SessionLogEntry::ToolResults {
            handoff_selection: None,
            results: vec![ToolOutput {
                id: None,
                name: "bash".into(),
                output: json!("a output"),
                markdown: None,
                content: Vec::new(),
                user_surfaces: Vec::new(),
                switch_agent: None,
                coalesce_key: None,
            }],
            timestamp: None,
        },
    ]
}

/// The provider tells a body read whether the active session has agent
/// instructions, since replay then skips system messages and a legacy round
/// stays open across one.
#[tokio::test]
async fn nats_body_reads_pair_across_a_system_message_only_with_agent_instructions(
) -> anyhow::Result<()> {
    let entries = round_split_by_a_system_message();
    for instructions in ["", "You are a test agent."] {
        let session = Session {
            agent_instructions: instructions.into(),
            ..Session::default()
        };
        let (_broker, provider) = provider_with_session(&entries, session).await?;
        let read = call(&provider, json!({"call_id": "a", "view": "body"}), false)
            .await
            .map_err(|error| match error {
                ToolError::Recoverable(error) | ToolError::Fatal(error) => error.to_string(),
            });
        if instructions.is_empty() {
            let Err(error) = read else {
                anyhow::bail!("paired across a system message without agent instructions");
            };
            assert!(error.contains("has no recorded result"), "{error}");
        } else {
            let output = read.map_err(anyhow::Error::msg)?;
            let text = output.value["content"][0]["text"]
                .as_str()
                .context("text block")?;
            assert!(text.contains("1: a output"), "{text}");
        }
    }
    Ok(())
}

/// The log target and agent-instructions pairing come from the session the
/// read was bound to: switching the active session after that changes neither.
#[tokio::test]
async fn nats_read_keeps_the_session_it_was_bound_to() -> anyhow::Result<()> {
    let session = Session {
        agent_instructions: "You are a test agent.".into(),
        ..Session::default()
    };
    let (_broker, provider) =
        provider_with_session(&round_split_by_a_system_message(), session).await?;
    let mut request =
        HistoryRead::parse(json!({"call_id": "a", "view": "body"})).map_err(anyhow::Error::msg)?;
    let active = provider
        .bind_active_session(&mut request)
        .map_err(|_| anyhow::anyhow!("bind"))?;
    // Another session, without agent instructions, becomes active mid-call.
    provider.config.write().session = Some(Session {
        id: "other1".into(),
        ..Session::default()
    });
    let abort = create_abort_signal();
    let (session, window, _) =
        SessionHistoryProvider::load_window(active, request.resolved(), None, &abort)
            .await
            .map_err(|_| anyhow::anyhow!("load"))?;
    let output = request
        .respond(window, &session, false)
        .await
        .map_err(anyhow::Error::msg)?;
    let text = output.value["content"][0]["text"]
        .as_str()
        .context("text block")?;
    assert!(text.contains("1: a output"), "{text}");
    Ok(())
}

/// The provider checks an `open_round` against the calls entry logged at its
/// index before pairing with it: the one a continuation would write pairs,
/// a hand-made one naming a message entry is refused.
#[tokio::test]
async fn nats_body_reads_check_open_round_against_the_log() -> anyhow::Result<()> {
    let session = Session {
        agent_instructions: "You are a test agent.".into(),
        ..Session::default()
    };
    let (_broker, provider) =
        provider_with_session(&round_split_by_a_system_message(), session).await?;
    let read = |entry: u64| {
        json!({
            "call_id": "a",
            "view": "body",
            "index_min": 3,
            "open_round": json!({"entry": entry, "calls": ["a"]}).to_string(),
        })
    };
    let output = call(&provider, read(2), false)
        .await
        .map_err(|_| anyhow::anyhow!("the logged round was refused"))?;
    let text = output.value["content"][0]["text"]
        .as_str()
        .context("text block")?;
    assert!(text.contains("1: a output"), "{text}");
    let Err(ToolError::Recoverable(error)) = call(&provider, read(1), false).await else {
        anyhow::bail!("a round naming a message entry was accepted");
    };
    let error = error.to_string();
    assert!(
        error.starts_with("open_round does not match the tool calls logged at entry 1"),
        "{error}"
    );
    Ok(())
}

/// A pointer's read arguments, followed across three compactions while the
/// log grows, deliver the same rows each time with a different
/// `scanned_through`. The result guard sees through that drift: the first
/// read is fresh, the read after a compaction is noted, and the next one is
/// withheld.
#[tokio::test]
async fn nats_following_a_pointer_across_compactions_withholds_the_same_rows() -> anyhow::Result<()>
{
    use crate::tool::{ToolCall, ToolResult};
    use harnx_core::loop_guard::{
        normalize_history_output, read_arguments, GuardModes, ToolRepeatGuard,
    };

    let body: String = (0..400)
        .map(|number| format!("source line {number:05} of the file being read\n"))
        .collect();
    let read = ToolCall::new(
        "fs_read".into(),
        json!({"path": "/x"}),
        Some("c1".into()),
        None,
    );
    let fixture = history_fixture(&[seeded_message()], Session::default()).await?;
    let calls_entry = fixture
        .log
        .append_event_async(&SessionLogEntry::ToolCalls {
            text: String::new(),
            thought: None,
            calls: vec![read],
            timestamp: None,
            fence_token: None,
        })
        .await?;
    let results_entry = fixture
        .log
        .append_event_async(&SessionLogEntry::ToolResults {
            handoff_selection: None,
            results: vec![ToolOutput {
                id: Some("c1".into()),
                name: "fs_read".into(),
                output: json!(body),
                markdown: None,
                content: Vec::new(),
                user_surfaces: Vec::new(),
                switch_agent: None,
                coalesce_key: None,
            }],
            timestamp: None,
        })
        .await?;
    // What a pointer to that result tells the model to read.
    let arguments = read_arguments(Some(results_entry as usize), Some("c1"));
    assert!(calls_entry < results_entry);

    let mut raw = Vec::new();
    for _ in 0..3 {
        let output = call(&fixture.provider, arguments.clone(), true)
            .await
            .map_err(|_| anyhow::anyhow!("history read {arguments} failed"))?;
        raw.push(output.value);
        // Later turns append to the log between the reads.
        fixture.log.append_event_async(&seeded_message()).await?;
        fixture.log.append_event_async(&seeded_message()).await?;
    }
    let page = |value: &Value| value["structuredContent"].clone();
    let rows = page(&raw[0])["events"].clone();
    let text = rows
        .as_array()
        .and_then(|rows| rows.last())
        .and_then(|row| row["text"].as_str())
        .context("result row")?;
    assert!(text.contains("source line 00100"), "{text}");
    for later in &raw[1..] {
        assert_ne!(
            page(later)["scanned_through"],
            page(&raw[0])["scanned_through"]
        );
        assert_eq!(page(later)["events"], page(&raw[0])["events"]);
        assert_ne!(later, &raw[0]);
        assert_eq!(
            normalize_history_output(later),
            normalize_history_output(&raw[0])
        );
    }

    let guard = parking_lot::Mutex::new(ToolRepeatGuard::default());
    guard.lock().configure(GuardModes {
        pointers: true,
        ..GuardModes::default()
    });
    let mut delivered = Vec::new();
    for (round, output) in raw.into_iter().enumerate() {
        let history = ToolCall::new(
            TOOL_NAME.into(),
            arguments.clone(),
            Some(format!("h{round}")),
            None,
        );
        // One compaction before each read after the first.
        guard.lock().begin_round(false, round);
        let finished = crate::tool_loop_guard::finish_round(
            Some(&guard),
            &fixture.config,
            vec![ToolResult::new(history.clone(), output.clone())],
            vec![],
            &[history],
        );
        assert!(finished.stop.is_none());
        delivered.push((output, finished.results[0].output.clone()));
    }
    let (first_raw, first) = &delivered[0];
    assert_eq!(first, first_raw);
    let note = delivered[1].1["content"]
        .as_array()
        .and_then(|blocks| blocks.last())
        .and_then(|block| block["text"].as_str())
        .context("re-read note")?;
    assert!(
        note.starts_with("[harnx] Same history read as before compaction"),
        "{note}"
    );
    assert_eq!(delivered[2].1["loop_guard"], "withheld");
    assert!(!delivered[2].1.to_string().contains("source line 00100"));
    Ok(())
}
