//! Anchor context accounting to the last response, never to cumulative turn usage.

use crate::{
    client::CompletionTokenUsage,
    config::{GlobalConfig, Input},
    tool::ToolResult,
};
use anyhow::Result;
use harnx_core::{model::estimate_tool_output_tokens, session::ContextTokens};

pub(super) fn record(
    config: &GlobalConfig,
    input: &Input,
    usage: &CompletionTokenUsage,
    results: &[ToolResult],
) -> Result<()> {
    if !input.with_session() || config.read().dry_run {
        return Ok(());
    }
    if usage.input_tokens == 0 {
        // Output-only usage cannot tell us the size of the existing context.
        if let Some(session) = config.write().session.as_mut() {
            session.context_tokens = None;
            session.update_tokens();
        }
        return Ok(());
    }

    // Persistence has already installed the response and results. Build the
    // carried context without re-appending this round's one-shot input suffix.
    let mut carried = input
        .clone()
        .merge_tool_results(String::new(), None, vec![]);
    carried.continue_output = None;
    carried.regenerate = false;
    carried.session_input_start = None;
    carried.injected_user_text = None;
    carried.injected_user_messages.clear();
    carried.hook_context = None;
    carried.timing_context = None;
    carried.context_size_note = None;
    carried.transient_note = None;
    let mut messages = crate::config::input::build_messages(&carried, config)?;
    let tools =
        harnx_core::tool_prompt::model_tools(input.resolved_tools.as_deref().unwrap_or_default());
    let model = input.agent().model();
    let prompt_growth = edited_prompt_tokens(input, config, &messages)?;
    crate::client::patch_messages(&mut messages, model);
    let added = results
        .iter()
        .map(estimate_tool_output_tokens)
        .sum::<usize>();
    let tokens = usize::try_from(usage.input_tokens.saturating_add(usage.output_tokens))
        .unwrap_or(usize::MAX)
        .saturating_add(added)
        .saturating_add(prompt_growth);
    if let Some(session) = config.write().session.as_mut() {
        session.context_tokens = Some(ContextTokens {
            model: model.id(),
            session_model: session.model().id(),
            tokens,
            message_estimate: session.model().total_tokens(&session.messages),
            request_estimate: model.estimate_request_tokens(&messages, &tools),
        });
        session.update_tokens();
    }
    Ok(())
}

fn edited_prompt_tokens(
    input: &Input,
    config: &GlobalConfig,
    carried: &[harnx_core::message::Message],
) -> Result<usize> {
    if !input.regenerate() && input.continue_output().is_none() {
        return Ok(0);
    }
    // Edit requests can omit the freshly rendered agent prompt. It is new
    // context on the next ordinary request, unlike the model prefix (patched
    // onto both requests), so do not hide it inside the carried baseline.
    let original = crate::config::input::build_messages(input, config)?;
    let system_tokens = |messages: &[harnx_core::message::Message]| {
        messages
            .iter()
            .filter(|message| message.role.is_system())
            .map(|message| {
                input
                    .agent()
                    .model()
                    .messages_tokens(std::slice::from_ref(message))
            })
            .sum::<usize>()
    };
    Ok(system_tokens(carried).saturating_sub(system_tokens(&original)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, ConfigLock};
    use crate::tool::ToolCall;
    use harnx_core::{
        message::{Message, MessageContent, MessageContentToolCalls, MessageRole},
        model::Model,
    };
    use serde_json::json;
    use std::sync::Arc;

    fn fixture() -> (GlobalConfig, Input) {
        let mut config = Config::default();
        let mut session = crate::config::session::new(&config, "context", None).unwrap();
        session.messages = vec![Message::new(
            MessageRole::User,
            MessageContent::Text("short input".into()),
        )];
        config.session = Some(session);
        let config = Arc::new(ConfigLock::new(config));
        let input = crate::config::input::from_str(&config, "short input", None);
        (config, input)
    }

    #[test]
    fn latest_response_replaces_prior_count_and_drives_compaction_and_status() {
        let (config, mut input) = fixture();
        for tokens in [200_000, 150_001, 149_000] {
            record(
                &config,
                &input,
                &CompletionTokenUsage {
                    input_tokens: tokens - 1000,
                    output_tokens: 1000,
                    cached_tokens: tokens - 2000,
                    ..Default::default()
                },
                &[],
            )
            .unwrap();
            let guard = config.read();
            let session = guard.session.as_ref().unwrap();
            assert_eq!(session.tokens_usage().0, tokens as usize);
            assert_eq!(session.need_compress(150_000), tokens > 150_000);
            let count = session.context_tokens.as_ref().unwrap();
            assert_eq!(
                count.request_tokens(input.agent().model(), count.request_estimate),
                Some(tokens as usize)
            );
            drop(guard);
            assert_eq!(
                super::super::compaction::request_needs_compaction(&config, &mut input).unwrap(),
                tokens > 150_000
            );
        }
    }

    #[test]
    fn tool_output_is_added_once_without_recounting_reasoning_signatures() {
        let (config, mut input) = fixture();
        let result = ToolResult::new(
            ToolCall::new(
                "read".into(),
                json!({}),
                Some("call".into()),
                Some("opaque".repeat(10_000)),
            ),
            json!({"code": "identifier();".repeat(100)}),
        );
        config
            .write()
            .session
            .as_mut()
            .unwrap()
            .messages
            .push(Message::new(
                MessageRole::Tool,
                MessageContent::ToolCalls(MessageContentToolCalls::new(
                    vec![result.clone()],
                    "answer".into(),
                    Some("reasoning".repeat(100)),
                )),
            ));
        input = input.merge_tool_results("answer".into(), None, vec![result.clone()]);
        record(
            &config,
            &input,
            &CompletionTokenUsage {
                input_tokens: 100_000,
                output_tokens: 1000,
                ..Default::default()
            },
            std::slice::from_ref(&result),
        )
        .unwrap();
        let expected = 101_000 + estimate_tool_output_tokens(&result);
        assert_eq!(config.read().session.as_ref().unwrap().tokens(), expected);
        let messages = crate::config::input::build_messages(&input, &config).unwrap();
        let estimate = input
            .agent()
            .model()
            .estimate_request_tokens(&messages, &[]);
        let count = config
            .read()
            .session
            .as_ref()
            .unwrap()
            .context_tokens
            .clone()
            .unwrap();
        assert_eq!(
            count.request_tokens(input.agent().model(), estimate),
            Some(expected)
        );
        input.set_injected_user_text("new injected content ".repeat(100));
        let messages = crate::config::input::build_messages(&input, &config).unwrap();
        let grown = input
            .agent()
            .model()
            .estimate_request_tokens(&messages, &[]);
        assert_eq!(
            count.request_tokens(input.agent().model(), grown),
            Some(expected + grown - estimate)
        );
    }

    #[test]
    fn unavailable_usage_and_model_switches_use_estimates() {
        let (config, mut input) = fixture();
        let usage = CompletionTokenUsage {
            input_tokens: 200_000,
            ..Default::default()
        };
        record(&config, &input, &usage, &[]).unwrap();
        input.agent_mut().set_model(Model::new("other", "model"));
        let count = config
            .read()
            .session
            .as_ref()
            .unwrap()
            .context_tokens
            .clone()
            .unwrap();
        assert_eq!(count.request_tokens(input.agent().model(), 42), None);
        record(&config, &input, &CompletionTokenUsage::default(), &[]).unwrap();
        let guard = config.read();
        let session = guard.session.as_ref().unwrap();
        assert!(session.context_tokens.is_none());
        assert_eq!(
            session.tokens(),
            session.model().total_tokens(&session.messages)
        );
    }

    #[test]
    fn actual_count_respects_small_model_window_and_disabled_threshold() {
        let (config, mut input) = fixture();
        let mut model = Model::new("test", "small");
        model.data_mut().max_input_tokens = Some(128_000);
        input.agent_mut().set_model(model.clone());
        config.write().session.as_mut().unwrap().set_model(model);
        record(
            &config,
            &input,
            &CompletionTokenUsage {
                input_tokens: 116_000,
                ..Default::default()
            },
            &[],
        )
        .unwrap();
        assert!(super::super::compaction::request_needs_compaction(&config, &mut input).unwrap());
        assert!(config
            .read()
            .session
            .as_ref()
            .unwrap()
            .need_compress(150_000));
        config.write().session.as_mut().unwrap().compress_threshold = Some(0);
        assert!(!super::super::compaction::request_needs_compaction(&config, &mut input).unwrap());
    }

    #[test]
    fn dry_run_preserves_existing_provider_context() {
        let (config, input) = fixture();
        record(
            &config,
            &input,
            &CompletionTokenUsage {
                input_tokens: 160_000,
                ..Default::default()
            },
            &[],
        )
        .unwrap();
        config.write().dry_run = true;
        record(&config, &input, &CompletionTokenUsage::default(), &[]).unwrap();
        assert_eq!(config.read().session.as_ref().unwrap().tokens(), 160_000);
        assert!(config
            .read()
            .session
            .as_ref()
            .unwrap()
            .context_tokens
            .is_some());
    }

    #[test]
    fn edited_turns_and_prefixes_do_not_recount_the_carried_response() {
        for regenerate in [false, true] {
            let (config, mut input) = fixture();
            let mut model = Model::new("test", "prefixed");
            model.data_mut().system_prompt_prefix = Some(vec!["model prefix ".repeat(1000)]);
            input.agent_mut().set_model(model.clone());
            config.write().session.as_mut().unwrap().set_model(model);
            config
                .write()
                .session
                .as_mut()
                .unwrap()
                .messages
                .push(Message::new(
                    MessageRole::Assistant,
                    MessageContent::Text("persisted reply ".repeat(1000)),
                ));
            input.regenerate = regenerate;
            input.continue_output = (!regenerate).then(|| "earlier answer".into());
            record(
                &config,
                &input,
                &CompletionTokenUsage {
                    input_tokens: 100_000,
                    output_tokens: 1000,
                    ..Default::default()
                },
                &[],
            )
            .unwrap();
            input.regenerate = false;
            input.continue_output = None;
            input = input.merge_tool_results(String::new(), None, vec![]);
            let mut messages = crate::config::input::build_messages(&input, &config).unwrap();
            crate::client::patch_messages(&mut messages, input.agent().model());
            let estimate = input
                .agent()
                .model()
                .estimate_request_tokens(&messages, &[]);
            let count = config
                .read()
                .session
                .as_ref()
                .unwrap()
                .context_tokens
                .clone()
                .unwrap();
            assert_eq!(
                count.request_tokens(input.agent().model(), estimate),
                Some(101_000)
            );
        }
    }

    #[test]
    fn edited_requests_estimate_agent_prompt_added_on_next_normal_request() {
        let (config, mut input) = fixture();
        let mut agent =
            harnx_core::agent_config::AgentConfig::from_prompt(&"agent instructions ".repeat(1000));
        agent.set_model(input.agent().model().clone());
        crate::config::input::set_agent(&mut input, &config, agent);
        input.regenerate = true;
        let usage = CompletionTokenUsage {
            input_tokens: 100_000,
            output_tokens: 1000,
            ..Default::default()
        };
        record(&config, &input, &usage, &[]).unwrap();
        let count = config
            .read()
            .session
            .as_ref()
            .unwrap()
            .context_tokens
            .clone()
            .unwrap();
        let prompt =
            harnx_core::text::estimate_context_token_length(&"agent instructions ".repeat(1000));
        assert_eq!(count.tokens, 101_000 + prompt);
    }

    #[test]
    fn successful_compaction_and_clear_discard_provider_baseline() {
        let (config, input) = fixture();
        let usage = CompletionTokenUsage {
            input_tokens: 200_000,
            ..Default::default()
        };
        record(&config, &input, &usage, &[]).unwrap();
        crate::config::session::compress(
            config.write().session.as_mut().unwrap(),
            "summary".into(),
        );
        assert!(config
            .read()
            .session
            .as_ref()
            .unwrap()
            .context_tokens
            .is_none());
        assert_eq!(config.read().session.as_ref().unwrap().tokens(), 0);
        record(&config, &input, &usage, &[]).unwrap();
        crate::config::session::clear_messages_after_persisted_clear(
            config.write().session.as_mut().unwrap(),
        );
        assert!(config
            .read()
            .session
            .as_ref()
            .unwrap()
            .context_tokens
            .is_none());
    }

    #[test]
    fn turn_end_restores_context_and_legacy_boundaries_fall_back() {
        use harnx_core::session::SessionLogEntry;
        let (config, input) = fixture();
        record(
            &config,
            &input,
            &CompletionTokenUsage {
                input_tokens: 160_000,
                output_tokens: 100,
                ..Default::default()
            },
            &[],
        )
        .unwrap();
        let original = config.read().session.clone().unwrap();
        let mut entries = vec![
            (
                0,
                SessionLogEntry::Message {
                    id: None,
                    role: MessageRole::User,
                    content: original.messages[0].content.clone(),
                    timestamp: None,
                    fence_token: None,
                },
            ),
            (
                1,
                SessionLogEntry::TurnEnd {
                    through_seq: 1,
                    fence_token: 0,
                    timestamp: None,
                    usage: None,
                    context_tokens: original.context_tokens.clone(),
                },
            ),
        ];
        let base = harnx_core::session::Session {
            model: original.model().clone(),
            ..Default::default()
        };
        let replay = |entries: &[(usize, SessionLogEntry)]| {
            crate::config::session::replay_nats_entries_into_session(
                entries,
                "context",
                base.clone(),
                false,
            )
            .unwrap()
        };
        assert_eq!(replay(&entries).tokens(), 160_100);
        entries.push((
            2,
            SessionLogEntry::EditEntries {
                from: 0,
                to: 0,
                replacements: vec![],
            },
        ));
        assert!(replay(&entries).context_tokens.is_none());
        entries.pop();
        entries.push((
            2,
            SessionLogEntry::Compress {
                prompt: "summary".into(),
            },
        ));
        assert!(replay(&entries).context_tokens.is_none());
        let SessionLogEntry::TurnEnd { context_tokens, .. } = &mut entries[1].1 else {
            unreachable!()
        };
        *context_tokens = None;
        entries.pop();
        let legacy = replay(&entries);
        assert_eq!(
            legacy.tokens(),
            legacy.model().total_tokens(&legacy.messages)
        );
    }
}
