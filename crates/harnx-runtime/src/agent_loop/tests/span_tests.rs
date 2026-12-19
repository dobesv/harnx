//! The `agent_turn` span `run_agent_turn` exports, on fresh turns and on
//! tool-round continuations.
use super::*;
use crate::config::Agent;
use harnx_core::agent_config::AgentConfig;
use harnx_core::message::{Message, MessageContent, MessageContentToolCalls};
use opentelemetry::{trace::SpanKind, KeyValue, Value as OtelValue};
use opentelemetry_sdk::trace::SpanData;

fn traced(test: impl std::future::Future<Output = ()>) -> Vec<SpanData> {
    harnx_telemetry::collect_test_spans(|| {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("current-thread runtime should build")
            .block_on(test);
    })
}

fn named<'a>(spans: &'a [SpanData], name: &str) -> &'a SpanData {
    spans
        .iter()
        .find(|span| span.name == name)
        .unwrap_or_else(|| panic!("no {name} span in {spans:#?}"))
}

fn attribute<'a>(span: &'a SpanData, key: &str) -> Option<&'a OtelValue> {
    span.attributes
        .iter()
        .find(|attribute| attribute.key.as_str() == key)
        .map(|attribute| &attribute.value)
}

fn assert_attribute(span: &SpanData, key: &'static str, value: impl Into<OtelValue>) {
    let expected = KeyValue::new(key, value);
    assert!(
        span.attributes.contains(&expected),
        "expected {expected:?} in {:#?}",
        span.attributes
    );
}

/// Assert the GenAI identity of an exported `agent_turn` span.
fn assert_agent_turn(span: &SpanData, agent: &str, session_id: &str) {
    assert_eq!(span.span_kind, SpanKind::Internal);
    assert_attribute(span, "gen_ai.operation.name", "invoke_agent");
    for key in ["gen_ai.agent.name", "harnx.agent.name"] {
        assert_attribute(span, key, agent.to_string());
    }
    for key in ["gen_ai.conversation.id", "harnx.session.id"] {
        assert_attribute(span, key, session_id.to_string());
    }
}

/// A config with a session, as a worker holds one for a turn.
fn session_config(config: Config) -> (GlobalConfig, String) {
    let mut config = config;
    let mut session = crate::config::session::new(&config, "span_test", None).unwrap();
    crate::config::session::attach_memory_log(&mut session);
    let session_id = session.id().to_string();
    config.session = Some(session);
    (Arc::new(ConfigLock::new(config)), session_id)
}

fn text_reply(reply: &'static str) -> AgentCallFn {
    Arc::new(move |_, _, _| {
        Box::pin(async move {
            Ok((
                reply.to_string(),
                None,
                vec![],
                CompletionTokenUsage::default(),
            ))
        })
    })
}

#[test]
fn fresh_turn_exports_invoke_agent_as_parent_of_its_chat_request() {
    harnx_core::require_nextest();
    let model = priced_metrics_model();
    let mut agent = Agent::new(AgentConfig::from_markdown("coder", "You write code.").unwrap());
    agent.set_model(model.clone());
    let (config, session_id) = session_config(Config {
        data: harnx_core::config_data::ConfigData {
            stream: false,
            ..Default::default()
        },
        model: model.clone(),
        agent: Some(agent),
        ..Default::default()
    });
    let mock = Arc::new(
        MockClient::builder()
            .model(model.clone())
            .add_turn(metrics_mock_turn("all done", None, (1, 1, 0, 0)))
            .build(),
    );
    let ctx = metrics_loop_context(config);

    let spans = traced(async {
        let _guard = TestStateGuard::new(Some(mock)).await;
        let mut input = crate::config::input::from_str(&ctx.config, "do work", None);
        input.agent_mut().set_model(model.clone());
        let result = run_agent_loop(&ctx, input).await.expect("turn completes");
        assert!(matches!(result, LoopResult::Completed));
    });

    let turn = named(&spans, "invoke_agent coder");
    assert_agent_turn(turn, "coder", &session_id);
    assert!(!spans.iter().any(|span| span.name == "agent_turn"));
    // The model request still nests under the turn: chat → llm_call → turn.
    let request = named(&spans, "chat metrics-model");
    let call = named(&spans, "llm_call");
    assert_eq!(request.parent_span_id, call.span_context.span_id());
    assert_eq!(call.parent_span_id, turn.span_context.span_id());
}

/// Whether `ancestor` is among `span`'s exported ancestors.
fn has_ancestor(spans: &[SpanData], span: &SpanData, ancestor: &SpanData) -> bool {
    let mut parent_id = span.parent_span_id;
    while let Some(parent) = spans
        .iter()
        .find(|candidate| candidate.span_context.span_id() == parent_id)
    {
        if parent.span_context.span_id() == ancestor.span_context.span_id() {
            return true;
        }
        parent_id = parent.parent_span_id;
    }
    false
}

/// A resumed turn: the session log ends with a tool round awaiting approval
/// and no current agent, so the session's agent names the turn. The model
/// then calls `harnx_read_session_meta` and finishes.
#[test]
fn tool_round_continuation_exports_invoke_agent_as_parent_of_its_children() {
    harnx_core::require_nextest();
    let model = priced_metrics_model();
    let (config, session_id) = session_config(Config {
        data: harnx_core::config_data::ConfigData {
            stream: false,
            ..Default::default()
        },
        model: model.clone(),
        ..Default::default()
    });
    let call = ToolCall::new(
        "noop".to_string(),
        json!({}),
        Some("call-1".to_string()),
        None,
    );
    {
        let mut guard = config.write();
        let session = guard.session.as_mut().unwrap();
        session.agent_name = Some("reviewer".to_string());
        session.messages.push(
            Message::new(MessageRole::User, MessageContent::Text("prompt".into())).with_log_seq(1),
        );
        session.messages.push(
            Message::new(
                MessageRole::Tool,
                MessageContent::ToolCalls(MessageContentToolCalls::new(
                    vec![harnx_core::tool::ToolResult::new(call.clone(), json!({}))],
                    "calling tool".to_string(),
                    None,
                )),
            )
            .with_log_seq(2),
        );
    }
    let meta_call = ToolCall::new(
        crate::session_meta_tool::READ_TOOL_NAME.to_string(),
        json!({}),
        Some("call-2".to_string()),
        None,
    );
    let mock = Arc::new(
        MockClient::builder()
            .model(model.clone())
            .add_turn(
                MockTurnBuilder::new()
                    .output(ChatCompletionsOutput {
                        text: "reading metadata".to_string(),
                        tool_calls: vec![meta_call],
                        ..Default::default()
                    })
                    .build(),
            )
            .add_turn(metrics_mock_turn("done", None, (1, 1, 0, 0)))
            .build(),
    );
    let ctx = metrics_loop_context(config);

    let spans = traced(async {
        let _guard = TestStateGuard::new(Some(mock)).await;
        let mut input = crate::config::input::from_str(&ctx.config, "prompt", None);
        input.agent_mut().set_model(model.clone());
        input.agent_mut().set_use_tools(Some(vec![
            crate::session_meta_tool::READ_TOOL_NAME.to_string()
        ]));
        let round = PendingToolRound {
            seq: 2,
            output: "calling tool".to_string(),
            thought: None,
            calls: vec![call],
        };
        let decisions = vec![ToolApprovalDecision {
            tool_call_id: "call-1".to_string(),
            approved: false,
            reason: Some("denied".to_string()),
        }];
        let result = harnx_core::sink::with_agent_event_sink(
            Arc::new(CollectingSink::default()),
            continue_agent_loop_from_tool_round(&ctx, input, round, decisions, Default::default()),
        )
        .await
        .expect("continuation completes");
        assert!(matches!(result, LoopResult::Completed));
    });

    let turn = named(&spans, "invoke_agent reviewer");
    assert_agent_turn(turn, "reviewer", &session_id);
    assert_eq!(
        spans
            .iter()
            .filter(|span| span.name.starts_with("invoke_agent"))
            .count(),
        1,
        "one resumed turn exports one invoke_agent span"
    );
    // Both model requests nest under the resumed turn: chat → llm_call → turn.
    let requests: Vec<_> = spans
        .iter()
        .filter(|span| span.name == "chat metrics-model")
        .collect();
    assert_eq!(requests.len(), 2, "two model requests: {spans:#?}");
    for request in requests {
        let call = spans
            .iter()
            .find(|span| span.span_context.span_id() == request.parent_span_id)
            .expect("chat span has an exported parent");
        assert_eq!(call.name, "llm_call");
        assert_eq!(call.parent_span_id, turn.span_context.span_id());
    }
    // The tool the resumed turn dispatched runs inside the turn too.
    let tool_name = format!("execute_tool {}", crate::session_meta_tool::READ_TOOL_NAME);
    let tool = named(&spans, &tool_name);
    assert!(
        has_ancestor(&spans, tool, turn),
        "{tool_name} must descend from invoke_agent reviewer: {spans:#?}"
    );
    assert_attribute(tool, "gen_ai.tool.call.id", "call-2");
}

#[test]
fn turn_without_an_agent_or_session_exports_the_bare_operation() {
    harnx_core::require_nextest();
    let config = Arc::new(ConfigLock::new(Config::default()));
    let ctx = make_test_context(config, text_reply("done"), no_op_tool_round());

    let spans = traced(async {
        let input = crate::config::input::from_str(&ctx.config, "hi", None);
        run_agent_loop(&ctx, input).await.expect("turn completes");
    });

    let turn = named(&spans, "invoke_agent");
    assert_attribute(turn, "gen_ai.operation.name", "invoke_agent");
    for key in [
        "gen_ai.agent.name",
        "gen_ai.conversation.id",
        "harnx.agent.name",
        "harnx.session.id",
    ] {
        assert!(attribute(turn, key).is_none(), "unexpected {key}");
    }
}

/// `run_agent_loop` marks its model call as a turn. Only a marked turn
/// records its request's messages without an explicit `TraceInput`, so the
/// recorded input shows the marking reached the chat span.
#[test]
fn turn_records_its_input_messages_when_capture_is_on() {
    harnx_core::require_nextest();
    use harnx_core::trace_capture::{attr, TraceContentCapture};
    let model = priced_metrics_model();
    let (config, _) = session_config(Config {
        data: harnx_core::config_data::ConfigData {
            stream: false,
            ..Default::default()
        },
        model: model.clone(),
        ..Default::default()
    });
    let mock = Arc::new(
        MockClient::builder()
            .model(model.clone())
            .add_turn(metrics_mock_turn("all done", None, (1, 1, 0, 0)))
            .build(),
    );
    let ctx = metrics_loop_context(config);

    let spans = traced(TraceContentCapture::all_enabled().scope(async {
        let _guard = TestStateGuard::new(Some(mock)).await;
        let mut input = crate::config::input::from_str(&ctx.config, "SENTINEL-TURN-PROMPT", None);
        input.agent_mut().set_model(model.clone());
        let result = run_agent_loop(&ctx, input).await.expect("turn completes");
        assert!(matches!(result, LoopResult::Completed));
    }));

    let call = named(&spans, "llm_call");
    assert_attribute(call, "harnx.llm.call.purpose", "turn");
    let request = named(&spans, "chat metrics-model");
    let messages = attribute(request, attr::INPUT_MESSAGES)
        .unwrap_or_else(|| panic!("no input messages in {:#?}", request.attributes))
        .as_str();
    assert!(messages.contains("SENTINEL-TURN-PROMPT"), "{messages}");
}

#[test]
fn experiment_turn_and_request_exports_follow_assigned_not_current_definition() {
    use harnx_core::agent_config::{ExperimentArm, ExperimentState};
    harnx_core::require_nextest();
    let cases = [
        (Some("trial"), Some(ExperimentArm::Baseline), false),
        (Some("trial"), Some(ExperimentArm::Variant), true),
        (None, Some(ExperimentArm::Baseline), false),
        (None, Some(ExperimentArm::Variant), false),
        (Some("different"), Some(ExperimentArm::Baseline), false),
        (Some("different"), Some(ExperimentArm::Variant), false),
    ];
    let spans = traced(async {
        for (definition, arm, _) in cases {
            let state = arm.map(|arm| ExperimentState::Assigned {
                label: "trial".into(),
                arm,
            });
            run_experiment_turn(definition, state.as_ref()).await;
        }
        for state in [
            Some(ExperimentState::Pending),
            Some(ExperimentState::None),
            None,
        ] {
            run_experiment_turn(Some("trial"), state.as_ref()).await;
        }
    });
    let turns: Vec<_> = spans
        .iter()
        .filter(|s| s.name == "invoke_agent coder")
        .collect();
    assert_eq!(turns.len(), 9);
    for (index, turn) in turns.iter().enumerate() {
        let call = spans
            .iter()
            .find(|s| s.name == "llm_call" && s.parent_span_id == turn.span_context.span_id())
            .unwrap();
        let request = spans
            .iter()
            .find(|s| s.parent_span_id == call.span_context.span_id())
            .unwrap();
        for span in [*turn, call, request] {
            assert_experiment_attributes(
                span,
                cases
                    .get(index)
                    .map(|(_, arm, applied)| (arm.unwrap(), *applied)),
            );
        }
        assert_attribute(request, "harnx.agent.name", "coder");
        assert_attribute(
            request,
            "harnx.gen_ai.model.id",
            priced_metrics_model().id(),
        );
    }
}

async fn run_experiment_turn(
    definition: Option<&str>,
    state: Option<&harnx_core::agent_config::ExperimentState>,
) {
    let model = priced_metrics_model();
    let markdown = definition.map(|label| format!("---\nexperiment:\n  label: {label}\n  patches: '.temperature = 0.2'\n---\nYou write code.")).unwrap_or_else(|| "You write code.".into());
    let mut agent = Agent::new(AgentConfig::from_markdown("coder", &markdown).unwrap());
    agent.set_model(model.clone());
    let mut config = Config {
        data: harnx_core::config_data::ConfigData {
            stream: false,
            ..Default::default()
        },
        model: model.clone(),
        agent: Some(agent),
        ..Default::default()
    };
    config
        .apply_session_agent_treatment(&Default::default(), &Default::default(), state)
        .unwrap();
    let (config, _) = session_config(config);
    let mock = Arc::new(
        MockClient::builder()
            .model(model)
            .add_turn(metrics_mock_turn("done", None, (1, 1, 0, 0)))
            .build(),
    );
    let _guard = TestStateGuard::new(Some(mock)).await;
    let ctx = metrics_loop_context(config);
    let input = crate::config::input::from_str(&ctx.config, "work", None);
    run_agent_loop(&ctx, input).await.unwrap();
}

fn assert_experiment_attributes(
    span: &SpanData,
    expected: Option<(harnx_core::agent_config::ExperimentArm, bool)>,
) {
    use harnx_core::agent_config::ExperimentArm;
    if let Some((arm, applied)) = expected {
        assert_attribute(span, "harnx.experiment.label", "trial");
        assert_attribute(
            span,
            "harnx.experiment.arm",
            match arm {
                ExperimentArm::Baseline => "baseline",
                ExperimentArm::Variant => "variant",
            },
        );
        assert_attribute(span, "harnx.experiment.applied", applied);
    } else {
        for key in [
            "harnx.experiment.label",
            "harnx.experiment.arm",
            "harnx.experiment.applied",
        ] {
            assert!(
                attribute(span, key).is_none(),
                "unexpected {key}: {span:#?}"
            );
        }
    }
}
