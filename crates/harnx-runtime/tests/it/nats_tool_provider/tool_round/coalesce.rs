//! A tool round keys each call that declares a coalescing rule when it emits
//! the call's Started event, persists that key on the call's result, and
//! replay reads it back from the result.
use super::*;
use harnx_core::coalesce::coalesce_key;
use harnx_core::event::{AgentEvent, AgentEventSink, ToolEvent};
use harnx_toolset::CoalesceRule;
use std::collections::HashMap;
use std::sync::Mutex;

// Agent-visible names: the tool server `waits` prefixes each raw name.
const METIS_WAIT: &str = "waits_metis_session_wait";
const PACKAGED_WAIT: &str = "waits_pantheon__argus_session_wait";
const PLAIN: &str = "waits_plain_tool";

fn raw_name(visible: &str) -> &str {
    visible.strip_prefix("waits_").unwrap()
}

/// Two sub-agent `session_wait` tools under different agent prefixes and a
/// tool with no rule. A wait with `fail: true` fails after it started.
struct WaitTools;

fn wait_spec(name: &str) -> ToolSpec {
    ToolSpec {
        name: raw_name(name).into(),
        description: "Wait for a prompt".into(),
        input_schema: json!({"type": "object"}),
        cancellation_guarantee: Default::default(),
        idempotent_hint: true,
        read_only_hint: true,
        timeout_secs: None,
        meta: None,
    }
    .with_coalesce(CoalesceRule::new(["session_id", "prompt_id"]))
}

#[async_trait]
impl Toolset for WaitTools {
    fn name(&self) -> &str {
        "waits"
    }

    fn tools(&self) -> Vec<ToolSpec> {
        let mut plain = wait_spec(PLAIN);
        plain.meta = None;
        vec![wait_spec(METIS_WAIT), wait_spec(PACKAGED_WAIT), plain]
    }

    async fn invoke(
        &self,
        _: &str,
        args: serde_json::Value,
        _: tokio_util::sync::CancellationToken,
    ) -> std::result::Result<serde_json::Value, ToolInvokeError> {
        if args["fail"].as_bool() == Some(true) {
            return Err(ToolInvokeError::Recoverable("prompt failed".into()));
        }
        Ok(json!({"content": [{"type": "text", "text": "settled"}]}))
    }
}

#[derive(Default)]
struct Events(Mutex<Vec<AgentEvent>>);

impl AgentEventSink for Events {
    fn emit(&self, event: AgentEvent) {
        self.0.lock().unwrap().push(event);
    }
}

impl Events {
    /// Started keys by call ID, in emission order.
    fn started_keys(&self) -> Vec<(String, Option<String>)> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter_map(|event| match event {
                AgentEvent::Tool(ToolEvent::Started {
                    id, coalesce_key, ..
                }) => Some((id.clone(), coalesce_key.clone())),
                _ => None,
            })
            .collect()
    }

    fn blocked_ids(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter_map(|event| match event {
                AgentEvent::Tool(ToolEvent::Blocked { id, .. }) => Some(id.clone()),
                _ => None,
            })
            .collect()
    }
}

fn call(name: &str, id: &str, arguments: serde_json::Value) -> ToolCall {
    ToolCall::new(name.into(), arguments, Some(id.into()), None)
}

fn expected_key(name: &str) -> Option<String> {
    coalesce_key(
        Some(&CoalesceRule::new(["session_id", "prompt_id"])),
        name,
        &json!({"session_id": "s1", "prompt_id": "p1"}),
    )
}

fn round_calls() -> Vec<ToolCall> {
    let args = json!({"session_id": "s1", "prompt_id": "p1"});
    vec![
        call(METIS_WAIT, "object-args", args.clone()),
        // Providers may send arguments as a JSON string.
        call(
            METIS_WAIT,
            "string-args",
            json!(r#"{"prompt_id": "p1", "session_id": "s1"}"#),
        ),
        call(PACKAGED_WAIT, "other-agent", args.clone()),
        call(
            METIS_WAIT,
            "failed",
            json!({"session_id": "s1", "prompt_id": "p1", "fail": true}),
        ),
        call(PLAIN, "no-rule", args),
        // Unparsable arguments are refused before the call starts.
        call(METIS_WAIT, "unparsable", json!("{not json")),
    ]
}

/// An agent that declares the three tools, so the round's declaration map
/// carries their rules.
fn waiting_agent() -> harnx_runtime::config::agent::Agent {
    let front = format!(
        "---\nuse_tools:\n  - {METIS_WAIT}\n  - {PACKAGED_WAIT}\n  - {PLAIN}\n---\nYou wait.\n"
    );
    harnx_runtime::config::agent::Agent::new(
        harnx_core::agent_config::AgentConfig::from_markdown("waiter", &front).unwrap(),
    )
}

async fn persisted_keys(harness: &RoundHarness) -> Result<HashMap<String, Option<String>>> {
    let entries = harness.log().load_events_async().await?;
    Ok(entries
        .iter()
        .filter_map(|(_, entry)| match entry {
            SessionLogEntry::ToolResults { results, .. } => Some(results),
            _ => None,
        })
        .flatten()
        .map(|output| (output.id.clone().unwrap(), output.coalesce_key.clone()))
        .collect())
}

#[tokio::test(flavor = "multi_thread")]
async fn started_keys_persist_on_results_and_replay_from_them() -> Result<()> {
    let Some(harness) = RoundHarness::start_with_toolset(WaitTools, "____waits").await? else {
        return Ok(());
    };
    harness.config.write().agent = Some(waiting_agent());
    let live = Arc::new(Events::default());
    harnx_core::sink::with_agent_event_sink(
        live.clone(),
        harness.run_round(round_calls(), ToolRoundPersistence::AppendCalls),
    )
    .await?;

    let live_keys: HashMap<_, _> = live.started_keys().into_iter().collect();
    let metis = expected_key(METIS_WAIT);
    assert!(metis.is_some());
    assert_eq!(live_keys["object-args"], metis);
    assert_eq!(live_keys["string-args"], metis, "JSON-string arguments");
    assert_eq!(live_keys["failed"], metis);
    assert_eq!(live_keys["other-agent"], expected_key(PACKAGED_WAIT));
    assert_ne!(
        live_keys["other-agent"], metis,
        "agents must not share keys"
    );
    assert_eq!(live_keys["no-rule"], None);
    assert!(
        !live_keys.contains_key("unparsable"),
        "a refused call never starts"
    );

    let persisted = persisted_keys(&harness).await?;
    for (id, key) in &live_keys {
        assert_eq!(&persisted[id], key, "persisted key for {id}");
    }
    assert_eq!(persisted["unparsable"], None);

    let replayed = Arc::new(Events::default());
    let entries = harness.log().load_events_async().await?;
    harnx_runtime::nats_session::replay_entries_to_sink(&entries, replayed.clone());
    let replay_keys: HashMap<_, _> = replayed.started_keys().into_iter().collect();
    assert_eq!(replay_keys.len(), 6, "every stored call replays");
    for (id, key) in &replay_keys {
        assert_eq!(key, &persisted[id], "replayed key for {id}");
    }

    harness.stop().await;
    Ok(())
}

/// Calls refused before they start never get a key: a denial saved by an old
/// approval hook and a loop-guard refusal both emit Blocked instead of
/// Started, and their results stay unkeyed in the log and on replay.
#[tokio::test(flavor = "multi_thread")]
async fn calls_refused_before_starting_stay_unkeyed() -> Result<()> {
    let Some(harness) = RoundHarness::start_with_toolset(WaitTools, "____waits").await? else {
        return Ok(());
    };
    harness.config.write().agent = Some(waiting_agent());
    let args = json!({"session_id": "s1", "prompt_id": "p1"});
    let live = Arc::new(Events::default());

    // A saved denial from an old approval round.
    let denied_call = call(METIS_WAIT, "denied", args.clone());
    let seq = harness
        .seed_saved_round(
            &harness.input(),
            "checking the time",
            std::slice::from_ref(&denied_call),
            &[("denied", "Wait for metis")],
        )
        .await?;
    let denial = harnx_core::tool::ToolResult::new(
        denied_call.clone(),
        json!({"is_error": true, "error": "denied by user"}),
    );
    harnx_core::sink::with_agent_event_sink(
        live.clone(),
        harness.run_round(
            vec![denied_call],
            ToolRoundPersistence::LegacyApprovals {
                seq,
                denied: vec![denial],
            },
        ),
    )
    .await?;

    // The loop guard lets an identical call run TOOL_REPEAT_LIMIT times in a
    // turn and refuses the next one.
    let guard = harnx_runtime::tool_loop_guard::ToolLoopGuardHandle::default();
    let limit = harnx_core::loop_guard::TOOL_REPEAT_LIMIT;
    for round in 0..=limit {
        harnx_core::sink::with_agent_event_sink(
            live.clone(),
            harness.run_guarded_round(
                vec![call(METIS_WAIT, &format!("repeat-{round}"), args.clone())],
                ToolRoundPersistence::AppendCalls,
                Some(guard.clone()),
            ),
        )
        .await?;
    }
    let refused = format!("repeat-{limit}");

    assert_eq!(live.blocked_ids(), ["denied".to_string(), refused.clone()]);
    let live_keys: HashMap<_, _> = live.started_keys().into_iter().collect();
    assert_eq!(live_keys.len(), limit, "only the calls that ran started");
    assert!(live_keys
        .values()
        .all(|key| *key == expected_key(METIS_WAIT)));
    for id in ["denied", refused.as_str()] {
        assert!(!live_keys.contains_key(id), "{id} never started");
    }

    let persisted = persisted_keys(&harness).await?;
    assert_eq!(persisted["denied"], None);
    assert_eq!(persisted[&refused], None);

    let replayed = Arc::new(Events::default());
    let entries = harness.log().load_events_async().await?;
    harnx_runtime::nats_session::replay_entries_to_sink(&entries, replayed.clone());
    let replay_keys: HashMap<_, _> = replayed.started_keys().into_iter().collect();
    assert_eq!(replay_keys["denied"], None);
    assert_eq!(replay_keys[&refused], None);
    assert_eq!(replay_keys["repeat-0"], expected_key(METIS_WAIT));

    harness.stop().await;
    Ok(())
}
