//! Gate rules of `harnx_agent_session_compact`, called on the provider
//! directly over a session that already holds the call's round, as it does
//! during tool execution.

use super::*;
use crate::agent_loop::compaction::{hard_threshold, request_tokens};
use crate::config::{Agent, Config, ConfigLock};
use harnx_core::message::MessageRole;
use harnx_core::session::{ContextTokens, SessionLogEntry, ToolOutput};
use harnx_core::tool::ToolCall;

const CALL_ID: &str = "compact-1";
const NOTES: &str = "Goal: rename parser. Files: src/parser.rs. Next: update callers.";

fn user(text: &str) -> SessionLogEntry {
    SessionLogEntry::Message {
        id: Some(format!("user:{text}")),
        role: MessageRole::User,
        content: MessageContent::Text(text.into()),
        timestamp: None,
        fence_token: None,
    }
}

fn round(calls: &[(&str, &str)], output: Value) -> [SessionLogEntry; 2] {
    [
        SessionLogEntry::ToolCalls {
            text: String::new(),
            thought: None,
            calls: calls
                .iter()
                .map(|(name, id)| {
                    ToolCall::new((*name).into(), json!({}), Some((*id).into()), None)
                })
                .collect(),
            timestamp: None,
            fence_token: None,
        },
        SessionLogEntry::ToolResults {
            handoff_selection: None,
            results: calls
                .iter()
                .map(|(name, id)| ToolOutput {
                    user_surfaces: Vec::new(),
                    id: Some((*id).into()),
                    name: (*name).into(),
                    output: output.clone(),
                    markdown: None,
                    content: vec![],
                    switch_agent: None,
                    coalesce_key: None,
                })
                .collect(),
            timestamp: None,
        },
    ]
}

fn read_round(id: &str, repeat: usize) -> [SessionLogEntry; 2] {
    round(
        &[("fs_read", id)],
        json!({"text": "parser source ".repeat(repeat)}),
    )
}

fn compact_round() -> [SessionLogEntry; 2] {
    round(&[(TOOL_NAME, CALL_ID)], json!({"text": "pending"}))
}

struct Setup {
    notice: Option<usize>,
    threshold: usize,
    tools: Vec<&'static str>,
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            notice: Some(4_000),
            threshold: 1_000_000,
            tools: vec![TOOL_NAME, crate::session_history::TOOL_NAME],
        }
    }
}

fn config(setup: Setup, entries: &[SessionLogEntry]) -> GlobalConfig {
    let mut front = String::from("---\n");
    if let Some(notice) = setup.notice {
        front.push_str(&format!("compact_notice_tokens: {notice}\n"));
    }
    front.push_str(&format!("compress_threshold: {}\n", setup.threshold));
    front.push_str("use_tools:\n");
    for tool in &setup.tools {
        front.push_str(&format!("  - {tool}\n"));
    }
    front.push_str("---\nYou are a test agent.\n");
    let agent = harnx_core::agent_config::AgentConfig::from_markdown("compactor", &front).unwrap();
    let mut config = Config {
        agent: Some(Agent::new(agent)),
        ..Default::default()
    };
    let base = crate::config::session::new(&config, "compact-tool", None).unwrap();
    let numbered: Vec<_> = entries
        .iter()
        .cloned()
        .enumerate()
        .map(|(i, e)| (i + 1, e))
        .collect();
    let session = crate::config::session::replay_nats_entries_into_session(
        &numbered,
        "compact-tool",
        base,
        false,
    )
    .unwrap();
    let mut session = session;
    let model = session.model().clone();
    // Tool execution records the round it's running; here that's the last
    // round in the log, under a durable sequence unlike any message's
    // `log_seq`, as on a shared stream.
    session.executing_tool_round = numbered.iter().rev().find_map(|(seq, entry)| match entry {
        SessionLogEntry::ToolCalls { calls, .. } => Some(harnx_core::session::ExecutingToolRound {
            seq: DURABLE_BASE + *seq as u64,
            call_ids: calls.iter().filter_map(|call| call.id.clone()).collect(),
            model: model.clone(),
        }),
        _ => None,
    });
    config.session = Some(session);
    Arc::new(ConfigLock::new(config))
}

const DURABLE_BASE: u64 = 1_000;

/// Earlier work, the current prompt, a large read and the compact round.
fn worthwhile() -> Vec<SessionLogEntry> {
    let mut entries = vec![user("Earlier request")];
    entries.extend(read_round("old-read", 2000));
    entries.push(user("Rename the parser module."));
    entries.extend(read_round("read-1", 3000));
    entries.extend(compact_round());
    entries
}

/// Durable sequence of the round executing now, the one the call is in.
fn latest_round(config: &GlobalConfig) -> u64 {
    let guard = config.read();
    let session = guard.session.as_ref().expect("a session");
    session
        .executing_tool_round
        .as_ref()
        .expect("an executing round")
        .seq
}

async fn call(config: &GlobalConfig, arguments: Value) -> Result<ToolProviderOutput, String> {
    // The compact round's sequence in `worthwhile()`, for a session that's gone.
    let round = if config.read().session.is_some() {
        latest_round(config)
    } else {
        7
    };
    call_as(config, arguments, Some(CALL_ID), Some(round)).await
}

/// Record `arguments` as the arguments the model sent for `tool_call_id`, as
/// the round's `ToolCalls` entry holds them.
fn record_arguments(config: &GlobalConfig, tool_call_id: &str, arguments: &Value) {
    let mut guard = config.write();
    let Some(session) = guard.session.as_mut() else {
        return;
    };
    for message in &mut session.messages {
        if let MessageContent::ToolCalls(calls) = &mut message.content {
            for result in &mut calls.tool_results {
                if result.call.id.as_deref() == Some(tool_call_id) {
                    result.call.arguments = arguments.clone();
                }
            }
        }
    }
}

/// A call whose recorded arguments are the ones dispatched, as without
/// middleware.
async fn call_as(
    config: &GlobalConfig,
    arguments: Value,
    tool_call_id: Option<&str>,
    tool_round: Option<u64>,
) -> Result<ToolProviderOutput, String> {
    if let Some(id) = tool_call_id {
        record_arguments(config, id, &arguments);
    }
    dispatch(config, arguments, tool_call_id, tool_round).await
}

/// Dispatch `arguments` to the provider without touching the recorded call.
async fn dispatch(
    config: &GlobalConfig,
    arguments: Value,
    tool_call_id: Option<&str>,
    tool_round: Option<u64>,
) -> Result<ToolProviderOutput, String> {
    let provider = SessionCompactProvider::new(config.clone());
    provider
        .call_tool_with_progress(
            TOOL_NAME,
            arguments,
            ToolCallOrigin {
                tool_call_id,
                tool_round,
                structured_result: false,
            },
            &harnx_core::abort::create_abort_signal(),
            Arc::new(NoopToolProgress),
        )
        .await
        .map_err(|error| match error {
            ToolError::Recoverable(error) | ToolError::Fatal(error) => error.to_string(),
        })
}

async fn refused(config: &GlobalConfig, arguments: Value) -> String {
    match call(config, arguments).await {
        Ok(output) => panic!("expected a refusal, got {:?}", output.value),
        Err(message) => message,
    }
}

fn notes(text: &str) -> Value {
    json!({"notes": text, "mode": null})
}

fn the_request(output: &ToolProviderOutput) -> &AgentCompactRequest {
    output
        .agent_compact
        .as_ref()
        .expect("a successful call schedules compaction")
}

#[tokio::test]
async fn accepted_call_schedules_with_its_call_id_and_mode() {
    let config = config(Setup::default(), &worthwhile());
    for (mode, expected) in [
        (json!(null), AgentCompactMode::Notes),
        (json!("notes"), AgentCompactMode::Notes),
        (json!("summarize"), AgentCompactMode::Summarize),
    ] {
        let output = call(&config, json!({"notes": NOTES, "mode": mode}))
            .await
            .unwrap();
        assert_eq!(
            the_request(&output),
            &AgentCompactRequest {
                mode: expected,
                tool_call_id: CALL_ID.into()
            }
        );
        assert_eq!(output.value["content"][0]["text"], SCHEDULED_TEXT);
    }
    // Omitted mode means notes, too.
    let output = call(&config, json!({"notes": NOTES})).await.unwrap();
    assert_eq!(the_request(&output).mode, AgentCompactMode::Notes);
}

#[test]
fn success_text_schedules_without_claiming_compaction_ran() {
    assert!(SCHEDULED_TEXT.contains("scheduled to run before your next request"));
    assert!(SCHEDULED_TEXT.contains("already been read and acted on"));
    assert!(SCHEDULED_TEXT.contains("next step in your notes"));
    assert!(!SCHEDULED_TEXT.to_lowercase().contains("compacted"));
}

#[tokio::test]
async fn notes_must_be_present_and_within_the_cap() {
    let config = config(Setup::default(), &worthwhile());
    for blank in ["", "   \n\t"] {
        let message = refused(&config, notes(blank)).await;
        assert!(message.contains("`notes` is empty"), "{message}");
    }
    let long = "n".repeat(MAX_NOTES_CHARS + 8_000);
    let message = refused(&config, notes(&long)).await;
    assert!(message.contains("40000 characters"), "{message}");
    assert!(message.contains("32000-character cap"), "{message}");
    // Exactly at the cap is fine, counted in characters, not bytes.
    call(&config, notes(&"é".repeat(MAX_NOTES_CHARS)))
        .await
        .unwrap();
    let message = refused(&config, json!({"mode": "notes"})).await;
    assert!(message.contains("`notes` is required"), "{message}");
}

#[tokio::test]
async fn invalid_mode_is_refused() {
    let config = config(Setup::default(), &worthwhile());
    for mode in [json!("clear"), json!(3), json!("")] {
        let message = refused(&config, json!({"notes": NOTES, "mode": mode})).await;
        assert!(message.contains("invalid mode"), "{message}");
    }
}

#[tokio::test]
async fn refused_without_a_session_or_while_compacting() {
    let config = config(Setup::default(), &worthwhile());
    config
        .write()
        .session
        .as_mut()
        .unwrap()
        .set_compressing(true);
    let message = refused(&config, notes(NOTES)).await;
    assert!(message.contains("already compacting"), "{message}");

    config.write().session = None;
    let message = refused(&config, notes(NOTES)).await;
    assert!(message.contains("no session"), "{message}");
}

#[tokio::test]
async fn refused_unless_called_by_the_model_in_a_known_round() {
    let config = config(Setup::default(), &worthwhile());
    let round = latest_round(&config);
    for (id, round) in [(None, Some(round)), (Some(CALL_ID), None)] {
        let message = call_as(&config, notes(NOTES), id, round).await.unwrap_err();
        assert!(message.contains("must be called by the model"), "{message}");
    }
}

/// The call is matched by both its durable round and its id: a call id the
/// executing round didn't dispatch, the right id under another round (the
/// message's own `log_seq` included), or no live round at all (orphan repair
/// replays a call outside one) is refused and schedules nothing.
#[tokio::test]
async fn refused_unless_round_and_call_id_both_match_the_executing_round() {
    let config = config(Setup::default(), &worthwhile());
    let round = latest_round(&config);
    assert!(call_as(&config, notes(NOTES), Some(CALL_ID), Some(round))
        .await
        .is_ok());
    let log_seq = {
        let guard = config.read();
        let messages = &guard.session.as_ref().unwrap().messages;
        let index = tool_round_index(messages, CALL_ID).unwrap();
        messages[index].log_seq.unwrap() as u64
    };
    assert_ne!(log_seq, round);
    for (id, at) in [
        ("other", round),
        ("read-1", round),
        (CALL_ID, round - 1),
        (CALL_ID, round + 1),
        (CALL_ID, log_seq),
    ] {
        let message = call_as(&config, notes(NOTES), Some(id), Some(at))
            .await
            .unwrap_err();
        assert!(
            message.contains(&format!(
                "this call ({id}) isn't part of the session's current tool round ({at})"
            )),
            "{message}"
        );
    }
    config
        .write()
        .session
        .as_mut()
        .unwrap()
        .executing_tool_round = None;
    let message = call_as(&config, notes(NOTES), Some(CALL_ID), Some(round))
        .await
        .unwrap_err();
    assert!(
        message.contains("only be requested from a live round"),
        "{message}"
    );
}

/// The round record names the call but the session has no message holding
/// it (swapped meanwhile): refused, not scheduled against some other round.
#[tokio::test]
async fn refused_when_the_rounds_message_is_missing() {
    let config = config(Setup::default(), &worthwhile());
    let round = latest_round(&config);
    config
        .write()
        .session
        .as_mut()
        .unwrap()
        .executing_tool_round
        .as_mut()
        .unwrap()
        .call_ids
        .push("ghost".into());
    let message = call_as(&config, notes(NOTES), Some("ghost"), Some(round))
        .await
        .unwrap_err();
    assert!(
        message.contains("couldn't find this call (ghost) in the session"),
        "{message}"
    );
}

#[tokio::test]
async fn refused_alongside_another_call_in_its_round() {
    let mut entries = worthwhile();
    entries.truncate(entries.len() - 2);
    entries.extend(round(
        &[("fs_read", "read-2"), (TOOL_NAME, CALL_ID)],
        json!({"text": "x"}),
    ));
    let config = config(Setup::default(), &entries);
    let message = refused(&config, notes(NOTES)).await;
    assert!(message.contains("only tool call in its round"), "{message}");
    assert!(message.contains("2 calls"), "{message}");
}

#[tokio::test]
async fn refused_without_history_read() {
    let config = config(
        Setup {
            tools: vec![TOOL_NAME],
            ..Default::default()
        },
        &worthwhile(),
    );
    let message = refused(&config, notes(NOTES)).await;
    assert!(
        message.contains(crate::session_history::TOOL_NAME) && message.contains("use_tools"),
        "{message}"
    );
}

/// The provider is registered for every agent, so an agent whose `use_tools`
/// leaves the tool out must still be refused, even with history_read selected
/// and a session worth compacting.
#[tokio::test]
async fn refused_unless_the_agent_selected_the_tool() {
    let config = config(
        Setup {
            tools: vec![crate::session_history::TOOL_NAME],
            ..Default::default()
        },
        &worthwhile(),
    );
    let message = refused(&config, notes(NOTES)).await;
    assert!(
        message.contains(&format!("{TOOL_NAME} isn't enabled for this agent"))
            && message.contains("use_tools"),
        "{message}"
    );
}

/// The size the gate compares is preflight's: the provider anchor plus an
/// estimate of the messages added since, over the session at tool time.
#[tokio::test]
async fn small_context_is_refused_with_the_anchored_size() {
    let config = config(
        Setup {
            notice: Some(100_000),
            ..Default::default()
        },
        &worthwhile(),
    );
    // Record the call's arguments before measuring, as the call will.
    record_arguments(&config, CALL_ID, &notes(NOTES));
    let mut input = crate::config::input::from_str(&config, "", None);
    input.tool_calls = Some(harnx_core::message::MessageContentToolCalls::new(
        Vec::new(),
        String::new(),
        None,
    ));
    hard_threshold(&config, &mut input).unwrap();
    let (_, estimate) = request_tokens(&config, &input).unwrap();
    // The anchor says the provider counted 3,000 more than estimated.
    let model = input.agent().model().id();
    config.write().session.as_mut().unwrap().context_tokens = Some(ContextTokens {
        model: model.clone(),
        session_model: model,
        tokens: estimate + 3_000,
        message_estimate: estimate,
        request_estimate: estimate,
    });
    let (anchored, _) = request_tokens(&config, &input).unwrap();
    assert_eq!(anchored, estimate + 3_000);
    assert!(anchored < 50_000);

    let message = refused(&config, notes(NOTES)).await;
    assert!(
        message.contains(&format!("about {anchored} tokens")),
        "{message} (estimate {estimate})"
    );
    assert!(
        message.contains("100000-token notice threshold"),
        "{message}"
    );

    // The same context passes once the anchor puts it over half the notice
    // threshold, so the anchor (not the bare estimate) decides.
    config
        .write()
        .session
        .as_mut()
        .unwrap()
        .context_tokens
        .as_mut()
        .unwrap()
        .tokens = 60_000;
    call(&config, notes(NOTES)).await.unwrap();
}

#[tokio::test]
async fn without_a_notice_threshold_half_the_hard_threshold_gates() {
    let setup = |threshold| Setup {
        notice: None,
        threshold,
        ..Default::default()
    };
    let message = refused(&config(setup(1_000_000), &worthwhile()), notes(NOTES)).await;
    assert!(
        message.contains("1000000-token compaction threshold"),
        "{message}"
    );
    call(&config(setup(10_000), &worthwhile()), notes(NOTES))
        .await
        .unwrap();
}

/// A large kept prompt dominates the context: compaction would drop a
/// sliver, so the call is refused.
#[tokio::test]
async fn little_reclaimable_content_is_refused() {
    let mut entries = vec![user("Earlier request")];
    entries.extend(read_round("old-read", 20));
    entries.push(user(&"Requirement detail. ".repeat(4000)));
    entries.extend(compact_round());
    let config = config(Setup::default(), &entries);
    let message = refused(&config, notes(NOTES)).await;
    assert!(
        message.contains("compacting now would free about"),
        "{message}"
    );
}

/// Right after an agent compaction only the kept prompt and the previous
/// compact round remain, so a second call has nothing worth dropping.
#[tokio::test]
async fn a_call_right_after_an_agent_compaction_is_refused() {
    let mut entries = vec![
        SessionLogEntry::Compress {
            prompt: "The earlier conversation was compacted at your request.".into(),
        },
        user("Rename the parser module."),
    ];
    entries.extend(round(&[(TOOL_NAME, "compact-0")], json!({"text": "ok"})));
    entries.extend(compact_round());
    let config = config(
        Setup {
            notice: Some(10),
            ..Default::default()
        },
        &entries,
    );
    let message = refused(&config, notes(NOTES)).await;
    assert!(
        message.contains("compacting now would free about"),
        "{message}"
    );
}

/// A large summary from an earlier compaction fills the context and there's
/// little else to drop. Notes mode replaces that summary with a short pointer,
/// which frees most of the context, so it's accepted; summarize mode's new
/// summary isn't known yet, so it's still refused.
#[tokio::test]
async fn notes_mode_counts_replacing_a_large_summary() {
    let mut entries = vec![
        SessionLogEntry::Compress {
            prompt: "Earlier work on the parser. ".repeat(4000),
        },
        user("Rename the parser module."),
    ];
    entries.extend(compact_round());
    let config = config(Setup::default(), &entries);
    let output = call(&config, notes(NOTES)).await.unwrap();
    assert_eq!(the_request(&output).mode, AgentCompactMode::Notes);
    let message = refused(&config, json!({"notes": NOTES, "mode": "summarize"})).await;
    assert!(
        message.contains("compacting now would free about"),
        "{message}"
    );
}

/// `mode` is optional, as the docs say, so a non-strict provider can leave it
/// out; null stays allowed for strict providers, which send every property.
#[test]
fn schema_requires_only_notes_and_accepts_a_null_mode() {
    let schema = tool_schema();
    assert_eq!(schema["required"], json!(["notes"]));
    assert_eq!(
        schema["properties"]["mode"]["type"],
        json!(["string", "null"])
    );
    assert!(schema["properties"]["mode"]["enum"]
        .as_array()
        .unwrap()
        .contains(&Value::Null));
}

/// Middleware can rewrite arguments before dispatch while the round keeps the
/// call as the model sent it. Changed notes or mode are refused, since the kept
/// call is where the agent reads its notes back; a rewrite that leaves them
/// alone (here, spelling the default mode out) still schedules.
#[tokio::test]
async fn arguments_rewritten_before_dispatch_must_keep_notes_and_mode() {
    let config = config(Setup::default(), &worthwhile());
    let round = Some(latest_round(&config));
    record_arguments(&config, CALL_ID, &notes(NOTES));

    let redacted = format!("{NOTES} [redacted]");
    for rewritten in [
        notes(&redacted),
        json!({"notes": NOTES, "mode": "summarize"}),
    ] {
        let message = match dispatch(&config, rewritten.clone(), Some(CALL_ID), round).await {
            Ok(output) => panic!("{rewritten}: expected a refusal, got {:?}", output.value),
            Err(message) => message,
        };
        assert!(message.contains("middleware changed"), "{message}");
    }

    let same = json!({"notes": NOTES, "mode": "notes"});
    let output = dispatch(&config, same, Some(CALL_ID), round).await.unwrap();
    assert_eq!(the_request(&output).mode, AgentCompactMode::Notes);
}
