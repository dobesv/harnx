use super::{call_chat_completions, call_chat_completions_streaming, Client};
use crate::config::{GlobalConfig, Input};
use crate::tool::ToolCall;
use crate::utils::{warning_text, AbortSignal};

use anyhow::Result;
use std::sync::Arc;

use harnx_client::ClientConfig;
use harnx_core::model::Model;
use harnx_engine::llm_call::LlmCallScope;
use harnx_engine::retry::{CallFuture, TurnContext};

#[cfg(test)]
#[path = "retry/fallback_tests.rs"]
mod fallback_tests;

#[cfg(test)]
#[path = "retry/span_tests.rs"]
mod span_tests;

pub use harnx_core::retry_config::ModelCooldownMap;

/// Token usage from a completion call.
pub use super::CompletionTokenUsage;

/// Emit a warning message as an `AgentEvent::Notice(Warning)` through the
/// process-wide `AgentEventSink`. If no sink is installed (e.g. a test
/// context that didn't set one up), fall back to stderr so the warning is
/// at least visible.
fn emit_retry_warning(msg: &str) {
    use harnx_core::event::{AgentEvent, NoticeEvent};
    let event = AgentEvent::Notice(NoticeEvent::Warning(msg.to_string()));
    if !harnx_core::sink::emit_agent_event(event) {
        eprintln!("{}", warning_text(&format!("⚠ {msg}")));
    }
}

/// Build a [`TurnContext`] snapshot from the global harnx config. The
/// resulting context holds a clone of the clients list plus a shared
/// handle to the cooldown map (so mutations propagate back to the
/// Config), and a warn callback that routes through harnx's UI /
/// stderr channel.
fn build_turn_context(config: &GlobalConfig) -> TurnContext {
    let cfg = config.read();
    TurnContext {
        default_model_id: cfg.model_id.clone(),
        clients: cfg.clients.clone(),
        model_cooldowns: cfg.model_cooldowns.clone(),
        warn_fn: Arc::new(|msg: &str| emit_retry_warning(msg)),
        // Emit structured AgentEvents (e.g. TurnEvent::ModelFallback) through
        // the global sink so the TUI can react to model changes.
        event_fn: Arc::new(|event: harnx_core::event::AgentEvent| {
            harnx_core::sink::emit_agent_event(event);
        }),
        // Route through harnx's `crate::client::init_client` wrapper so
        // the test-client override installed by `TestStateGuard` is
        // honoured. In production this delegates to
        // `harnx_client::init_client`; in tests it short-circuits to the
        // installed `MockClient`.
        init_client_fn: Arc::new(super::init_client),
        select_model_fn: Arc::new(|input, model| input.agent.set_model(model.clone())),
    }
}

fn record_llm_metrics(
    agent_name: &str,
    model: &Model,
    usage: &CompletionTokenUsage,
    clients: &[ClientConfig],
) {
    let client_name = model.client_name().to_owned();
    let model_name = model.name().to_owned();
    let provider = clients
        .iter()
        .find(|c| c.effective_name() == model.client_name())
        .map(|c| c.type_name())
        .unwrap_or("");

    // Token/cost metrics are recorded once at the retry wrapper, NOT at
    // ModelEvent::Usage/Final (double-count: tool loops emit multiple Usage;
    // Final duplicates the terminal call). This seam sees the correct agent,
    // fallback-corrected model, and prices for every call including sub-agents.
    for (usage_type, tokens) in [
        ("input", usage.input_tokens),
        ("output", usage.output_tokens),
        ("cached", usage.cached_tokens),
        ("cache_read", usage.cached_tokens),
        ("cache_write", usage.cache_write_tokens),
    ] {
        metrics::counter!(
            harnx_metrics::LLM_TOKENS_TOTAL,
            "agent" => agent_name.to_owned(),
            "client" => client_name.clone(),
            "model" => model_name.clone(),
            "provider" => provider,
            "type" => usage_type,
        )
        .increment(tokens);
    }

    match model.cost_usd(usage) {
        Some(cost) => {
            // Counter increments accept only u64, so cumulative f64 cost is a monotonic gauge.
            metrics::gauge!(
                harnx_metrics::LLM_COST_DOLLARS,
                "agent" => agent_name.to_owned(),
                "client" => client_name,
                "model" => model_name,
                "provider" => provider,
            )
            .increment(cost);
        }
        None if usage_has_tokens(usage) => {
            // `cost_usd` refuses to estimate a partial price rather than
            // under-reporting, so a call with tokens but no computable cost
            // used to vanish from every spend metric with no signal (#2638:
            // cached Gemini calls). Count it so the gap stays observable.
            metrics::counter!(
                harnx_metrics::LLM_UNPRICED_CALLS_TOTAL,
                "agent" => agent_name.to_owned(),
                "client" => client_name,
                "model" => model_name,
                "provider" => provider,
            )
            .increment(1);
        }
        None => {}
    }
}

/// Whether a usage report carries any tokens, separating a real but unpriced
/// call from an empty report when deciding to count unpriced spend.
fn usage_has_tokens(usage: &CompletionTokenUsage) -> bool {
    [
        usage.input_tokens,
        usage.output_tokens,
        usage.cached_tokens,
        usage.cache_write_tokens,
    ]
    .into_iter()
    .any(|tokens| tokens > 0)
}

/// Attempt an LLM call with retry (exponential backoff) and model fallback.
///
/// Iterates through the primary model and any fallbacks configured on the agent.
/// For each model, retries up to `retry_config.attempts` times on retryable errors.
/// On exhaustion or auth errors, sets a cooldown on the model and moves to the next.
/// A reply whose output starts repeating is retried at once with a note rather
/// than after a backoff, once per model per call. A model that repeats again
/// is skipped without a cooldown, and if the last model repeated, the call
/// fails with a `RepetitionStop`.
pub async fn call_with_retry_and_fallback(
    input: &mut Input,
    config: &GlobalConfig,
    abort_signal: AbortSignal,
) -> Result<(String, Option<String>, Vec<ToolCall>, CompletionTokenUsage)> {
    call_with_retry_and_fallback_custom(input, config, abort_signal, |input, client, cfg, abort| {
        Box::pin(default_call_fn(input, client, cfg, abort))
    })
    .await
}

/// Like [`call_with_retry_and_fallback`] but accepts a custom call function.
///
/// The `call_fn` closure is invoked for each attempt and receives the current
/// `Input`, a reference to the resolved `Client`, the `GlobalConfig`, and the
/// `AbortSignal`.  This allows callers (e.g. the TUI) to supply their own
/// streaming implementation while still benefiting from the retry/fallback loop.
///
/// The 4-arg closure shape is a harnx convenience — the underlying engine
/// loop takes a 3-arg closure `(input, client, abort)` and this wrapper
/// adapts by capturing `config` in the forwarded closure.
pub async fn call_with_retry_and_fallback_custom<F>(
    input: &mut Input,
    config: &GlobalConfig,
    abort_signal: AbortSignal,
    call_fn: F,
) -> Result<(String, Option<String>, Vec<ToolCall>, CompletionTokenUsage)>
where
    F: for<'a> Fn(&'a mut Input, &'a dyn Client, &'a GlobalConfig, AbortSignal) -> CallFuture<'a>
        + Send
        + Sync
        + 'static,
{
    let turn_ctx = build_turn_context(config);
    // Adapter: the engine's call_fn signature drops `&GlobalConfig`.
    // The caller's 4-arg closure expects `&'a GlobalConfig` that lives
    // for the same `'a` as input/client. A direct borrow of the outer
    // `config` reference cannot satisfy the HRTB (the borrow has one
    // fixed lifetime, but the engine closure is `for<'a>`). Instead we
    // clone the Arc-backed `GlobalConfig` once per LLM attempt and move
    // the clone into an `async move` block so the returned future is
    // fully self-owning. `call_fn` itself is wrapped in an Arc so it
    // can be cheaply cloned into each per-attempt future.
    let call_fn = Arc::new(call_fn);
    let config_for_closure: GlobalConfig = config.clone();
    let llm_call = open_llm_call(input, config);
    let aborted = abort_signal.clone();
    let retry = harnx_engine::retry::call_with_retry_and_fallback_custom(
        input,
        &turn_ctx,
        abort_signal,
        move |input, client, abort| {
            let call_fn = call_fn.clone();
            let config_owned = config_for_closure.clone();
            Box::pin(async move {
                if config_owned
                    .read()
                    .run_context
                    .as_ref()
                    .is_some_and(|record| record.is_expired_at(chrono::Utc::now()))
                {
                    return Err(crate::nats_session_metadata::run_limits::DeadlineExpired.into());
                }
                call_fn(input, client, &config_owned, abort).await
            })
        },
    );
    let result = llm_call.run(retry).await;
    // After a fallback the agent holds the model that answered.
    llm_call.finish(
        Some(input.agent().model().id().as_str()),
        result.as_ref().err(),
        aborted.aborted(),
    );
    let result = result?;

    let agent = input.agent();
    record_llm_metrics(agent.name(), agent.model(), &result.3, &turn_ctx.clients);

    Ok(result)
}

/// Open the tracing scope for one logical model call: its provider requests
/// are numbered within it and carry its session and agent.
fn open_llm_call(input: &Input, config: &GlobalConfig) -> Arc<LlmCallScope> {
    let (session_id, experiment) = {
        let config = config.read();
        (
            config
                .session
                .as_ref()
                .map(|session| session.id().to_owned()),
            // Title/compaction inputs use a helper agent. Assignment still
            // belongs to the active session, not that accounting identity.
            config
                .agent
                .as_ref()
                .and_then(|agent| agent.experiment_telemetry())
                .cloned(),
        )
    };
    LlmCallScope::new_with_experiment(
        harnx_engine::llm_call::current_purpose(),
        session_id,
        Some(input.agent().name().to_owned()),
        experiment,
    )
}

async fn default_call_fn(
    input: &mut Input,
    client: &dyn Client,
    config: &GlobalConfig,
    abort_signal: AbortSignal,
) -> Result<(String, Option<String>, Vec<ToolCall>, CompletionTokenUsage)> {
    if crate::config::input::stream(input, config) {
        call_chat_completions_streaming(input, client, config, abort_signal).await
    } else {
        call_chat_completions(input, true, false, client, config, abort_signal).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use super::super::LlmError;
    use crate::client::TestStateGuard;
    use crate::config::Config;
    use crate::config::ConfigLock;
    use crate::test_utils::{MockClient, MockTurnBuilder};
    use crate::utils::create_abort_signal;
    use harnx_core::retry_config::RetryConfig;
    use std::sync::Arc;
    use std::time::Duration;

    pub(super) fn make_config() -> GlobalConfig {
        let config = Config {
            data: harnx_core::config_data::ConfigData {
                stream: false,
                ..Default::default()
            },
            ..Default::default()
        };
        Arc::new(ConfigLock::new(config))
    }

    fn make_input(config: &GlobalConfig) -> Input {
        crate::config::input::from_str(config, "hello", None)
    }

    pub(super) fn provider_switch_context() -> TurnContext {
        let clients = [
            ("claude", ""),
            (
                "gemini",
                "models:\n  - name: gemini-2.5-pro\n    supports_vision: true\n",
            ),
        ]
        .into_iter()
        .map(|(provider, models)| {
            let yaml = format!("type: {provider}\napi_key: test-key\n{models}");
            let mut client: ClientConfig = serde_yaml::from_str(&yaml).unwrap();
            client.set_name(provider.to_string());
            client
        })
        .collect();
        TurnContext {
            default_model_id: "claude:claude-sonnet".to_string(),
            clients,
            model_cooldowns: Arc::new(parking_lot::Mutex::new(Default::default())),
            warn_fn: Arc::new(|_| {}),
            event_fn: Arc::new(|_| {}),
            init_client_fn: Arc::new(|_, model| {
                Ok(Box::new(MockClient::builder().model(model.clone()).build()))
            }),
            select_model_fn: Arc::new(|input, model| input.agent_mut().set_model(model.clone())),
        }
    }

    fn provider_switch_input(config: &GlobalConfig) -> Input {
        input_with_attempts(config, 1)
    }

    /// Claude with a Gemini fallback, each model tried `attempts` times
    /// with no delay between tries.
    pub(super) fn input_with_attempts(config: &GlobalConfig, attempts: u32) -> Input {
        let front_matter = format!(
            "---\nretry:\n  attempts: {attempts}\n  initial_delay_ms: 0\n  max_delay_ms: 0\n---\ntest"
        );
        let mut agent = harnx_core::agent_config::AgentConfig::from_markdown(
            "provider-switch-test",
            &front_matter,
        )
        .unwrap();
        agent.set_model(Model::new("claude", "claude-sonnet"));
        agent.set_model_fallbacks(vec!["gemini:gemini-2.5-pro".to_string()]);
        crate::config::input::from_str(config, "continue", Some(crate::config::Agent::new(agent)))
    }

    /// Test-support wrapper around the engine's inner retry loop that
    /// builds a `TurnContext` from `GlobalConfig` so test code can keep
    /// its existing `&GlobalConfig` calling style. Uses the same
    /// Arc-clone HRTB-friendly adapter pattern as
    /// [`call_with_retry_and_fallback_custom`].
    async fn try_model_with_retries(
        input: &mut Input,
        client: &dyn Client,
        config: &GlobalConfig,
        retry_config: &RetryConfig,
        abort_signal: AbortSignal,
    ) -> Result<(String, Option<String>, Vec<ToolCall>, CompletionTokenUsage)> {
        let turn_ctx = build_turn_context(config);
        let config_for_closure: GlobalConfig = config.clone();
        harnx_engine::retry::try_model_with_retries_custom(
            input,
            client,
            &turn_ctx,
            retry_config,
            abort_signal,
            &move |i, c, a| {
                let config_owned = config_for_closure.clone();
                Box::pin(async move { default_call_fn(i, c, &config_owned, a).await })
            },
        )
        .await
    }

    /// Test-only access to the engine's `compute_cooldown` with a
    /// `GlobalConfig` adapter so cooldown assertions stay readable.
    fn compute_cooldown(err: &anyhow::Error, config: &GlobalConfig, model_id: &str) -> Duration {
        let cfg = config.read();
        harnx_engine::retry::compute_cooldown(err, &cfg.clients, model_id)
    }

    fn find_llm_error(err: &anyhow::Error) -> Option<&LlmError> {
        harnx_engine::retry::find_llm_error(err)
    }

    #[tokio::test]
    async fn test_retry_on_rate_limit_then_success() {
        let rate_limit_err: anyhow::Error = LlmError {
            status: 429,
            message: "Rate limit exceeded".to_string(),
            retry_after: None,
        }
        .into();
        let mock = Arc::new(
            MockClient::builder()
                .error_on_stream(rate_limit_err)
                .add_turn(MockTurnBuilder::new().add_text_chunk("Hello back!").build())
                .build(),
        );
        let _guard = TestStateGuard::new(Some(mock)).await;

        let config = make_config();
        let mut input = make_input(&config);
        let abort = create_abort_signal();

        let client = crate::config::input::create_client(&input, &config).unwrap();
        let retry_config = RetryConfig {
            attempts: 3,
            initial_delay_ms: 10,
            max_delay_ms: 100,
        };
        let result =
            try_model_with_retries(&mut input, client.as_ref(), &config, &retry_config, abort)
                .await;
        assert!(
            result.is_ok(),
            "Expected success after retries, got: {:?}",
            result.err()
        );
        let (output, _, _, _) = result.unwrap();
        assert_eq!(output, "Hello back!");
    }

    #[tokio::test]
    async fn test_auth_error_no_retry() {
        let auth_err: anyhow::Error = LlmError {
            status: 401,
            message: "Invalid API key".to_string(),
            retry_after: None,
        }
        .into();
        let mock = Arc::new(MockClient::builder().error_on_stream(auth_err).build());
        let _guard = TestStateGuard::new(Some(mock)).await;

        let config = make_config();
        let mut input = make_input(&config);
        let abort = create_abort_signal();

        let client = crate::config::input::create_client(&input, &config).unwrap();
        let retry_config = RetryConfig {
            attempts: 3,
            initial_delay_ms: 10,
            max_delay_ms: 100,
        };
        let result =
            try_model_with_retries(&mut input, client.as_ref(), &config, &retry_config, abort)
                .await;
        assert!(result.is_err());

        let err = result.unwrap_err();
        let llm_err = find_llm_error(&err).unwrap();
        assert!(llm_err.is_auth_error());
        assert_eq!(llm_err.status, 401);
    }

    #[tokio::test]
    async fn test_all_retries_exhausted_returns_error() {
        let mock = Arc::new(
            MockClient::builder()
                .error_on_stream(
                    LlmError {
                        status: 500,
                        message: "err".into(),
                        retry_after: None,
                    }
                    .into(),
                )
                .error_on_stream(
                    LlmError {
                        status: 500,
                        message: "err".into(),
                        retry_after: None,
                    }
                    .into(),
                )
                .error_on_stream(
                    LlmError {
                        status: 500,
                        message: "err".into(),
                        retry_after: None,
                    }
                    .into(),
                )
                .build(),
        );
        let _guard = TestStateGuard::new(Some(mock)).await;

        let config = make_config();
        let mut input = make_input(&config);
        let abort = create_abort_signal();

        let client = crate::config::input::create_client(&input, &config).unwrap();
        let retry_config = RetryConfig {
            attempts: 3,
            initial_delay_ms: 10,
            max_delay_ms: 100,
        };
        let result =
            try_model_with_retries(&mut input, client.as_ref(), &config, &retry_config, abort)
                .await;
        assert!(
            result.is_err(),
            "Expected error after all retries exhausted"
        );

        let err = result.unwrap_err();
        let llm_err = find_llm_error(&err);
        assert!(llm_err.is_some(), "Expected LlmError, got: {}", err);
        assert_eq!(llm_err.unwrap().status, 500);
    }

    #[tokio::test]
    async fn test_non_retryable_error_fails_immediately() {
        let bad_request_err: anyhow::Error = LlmError {
            status: 400,
            message: "Invalid request".to_string(),
            retry_after: None,
        }
        .into();
        let mock = Arc::new(
            MockClient::builder()
                .error_on_stream(bad_request_err)
                .build(),
        );
        let _guard = TestStateGuard::new(Some(mock)).await;

        let config = make_config();
        let mut input = make_input(&config);
        let abort = create_abort_signal();

        let client = crate::config::input::create_client(&input, &config).unwrap();
        let retry_config = RetryConfig {
            attempts: 3,
            initial_delay_ms: 10,
            max_delay_ms: 100,
        };
        let result =
            try_model_with_retries(&mut input, client.as_ref(), &config, &retry_config, abort)
                .await;
        assert!(result.is_err());

        let err = result.unwrap_err();
        let llm_err = find_llm_error(&err).unwrap();
        assert_eq!(llm_err.status, 400);
    }

    #[test]
    fn test_compute_cooldown_with_retry_after() {
        let err: anyhow::Error = LlmError {
            status: 429,
            message: "Rate limited".to_string(),
            retry_after: Some(Duration::from_secs(30)),
        }
        .into();
        let config = make_config();
        let cooldown = compute_cooldown(&err, &config, "some-model");
        assert_eq!(cooldown, Duration::from_secs(30));
    }

    #[test]
    fn test_compute_cooldown_auth_error() {
        let err: anyhow::Error = LlmError {
            status: 401,
            message: "Unauthorized".to_string(),
            retry_after: None,
        }
        .into();
        let config = make_config();
        let cooldown = compute_cooldown(&err, &config, "some-model");
        assert!(cooldown > Duration::from_secs(365 * 24 * 3600));
    }

    #[test]
    fn test_compute_cooldown_default() {
        let err: anyhow::Error = LlmError {
            status: 500,
            message: "Server error".to_string(),
            retry_after: None,
        }
        .into();
        let config = make_config();
        let cooldown = compute_cooldown(&err, &config, "unknown-model");
        assert_eq!(
            cooldown,
            Duration::from_secs(harnx_engine::retry::DEFAULT_COOLDOWN_SECS)
        );
    }

    /// Shared retry config for retry-after tests: 3 attempts, small budget
    /// (20ms + 40ms = 60ms total) so tests run fast.
    fn retry_after_test_config() -> RetryConfig {
        RetryConfig {
            attempts: 3,
            initial_delay_ms: 20,
            max_delay_ms: 100,
        }
    }

    #[tokio::test]
    async fn test_retry_after_short_waits_server_hint_instead_of_backoff() {
        // retry_after (5ms) < remaining budget (60ms) — should retry and succeed.
        let rate_limit_err: anyhow::Error = LlmError {
            status: 429,
            message: "Rate limited".to_string(),
            retry_after: Some(Duration::from_millis(5)),
        }
        .into();
        let mock = Arc::new(
            MockClient::builder()
                .error_on_stream(rate_limit_err)
                .add_turn(MockTurnBuilder::new().add_text_chunk("ok").build())
                .build(),
        );
        let _guard = TestStateGuard::new(Some(mock)).await;

        let config = make_config();
        let mut input = make_input(&config);
        let abort = create_abort_signal();
        let client = crate::config::input::create_client(&input, &config).unwrap();

        let result = try_model_with_retries(
            &mut input,
            client.as_ref(),
            &config,
            &retry_after_test_config(),
            abort,
        )
        .await;
        assert!(
            result.is_ok(),
            "Expected success after retrying with server retry-after hint: {:?}",
            result.err()
        );
        let (output, _, _, _) = result.unwrap();
        assert_eq!(output, "ok");
    }

    #[tokio::test]
    async fn test_retry_after_long_exits_early_without_extra_attempts() {
        // retry_after (10s) > remaining budget (60ms) — should bail after 1 attempt.
        let rate_limit_err: anyhow::Error = LlmError {
            status: 429,
            message: "Rate limited".to_string(),
            retry_after: Some(Duration::from_millis(10_000)),
        }
        .into();
        let mock = Arc::new(
            MockClient::builder()
                .error_on_stream(rate_limit_err)
                .add_turn(
                    MockTurnBuilder::new()
                        .add_text_chunk("should not reach")
                        .build(),
                )
                .build(),
        );
        let _guard = TestStateGuard::new(Some(mock.clone())).await;

        let config = make_config();
        let mut input = make_input(&config);
        let abort = create_abort_signal();
        let client = crate::config::input::create_client(&input, &config).unwrap();

        let result = try_model_with_retries(
            &mut input,
            client.as_ref(),
            &config,
            &retry_after_test_config(),
            abort,
        )
        .await;
        assert!(
            result.is_err(),
            "Expected error when retry-after exceeds budget"
        );

        let err = result.unwrap_err();
        let llm_err = find_llm_error(&err).expect("Expected LlmError");
        assert_eq!(llm_err.status, 429);

        // Only 1 call should have been made — no spurious retries before the bail.
        assert_eq!(
            mock.conversation_history().conversation_history.len(),
            1,
            "Expected exactly 1 attempt before bailing on long retry-after"
        );
    }

    #[tokio::test]
    async fn test_invalid_fallback_model_reports_warning_and_skips() {
        // Primary model fails with a retryable error; the only fallback is an
        // invalid model name that cannot be resolved.  The function should:
        //   1. Emit a warning about the invalid fallback model up-front.
        //   2. Still fail with the primary model's error (not silently succeed).
        let mock = Arc::new(
            MockClient::builder()
                .error_on_stream(
                    LlmError {
                        status: 429,
                        message: "Rate limit".into(),
                        retry_after: None,
                    }
                    .into(),
                )
                .build(),
        );
        let _guard = TestStateGuard::new(Some(mock)).await;

        let config = make_config();
        let mut input = make_input(&config);
        input
            .agent_mut()
            .set_model_fallbacks(vec!["nonexistent-client:bogus-model".to_string()]);

        let abort = create_abort_signal();
        let result =
            call_with_retry_and_fallback_custom(&mut input, &config, abort, |i, c, cfg, a| {
                Box::pin(default_call_fn(i, c, cfg, a))
            })
            .await;

        assert!(
            result.is_err(),
            "Expected error when primary fails and fallback is invalid"
        );

        // The invalid fallback should have been placed on infinite cooldown.
        assert!(
            config
                .read()
                .model_cooldowns
                .lock()
                .is_on_cooldown("nonexistent-client:bogus-model"),
            "Invalid fallback model should be on cooldown"
        );
    }

    fn provider_switch_history() -> Arc<Vec<harnx_core::message::Message>> {
        use harnx_core::message::{Message, MessageContent, MessageContentToolCalls, MessageRole};
        use harnx_core::tool::{ReasoningProtocol, ReasoningProvenance, ToolResult};

        let call = ToolCall::new(
            "ClaudeTool".to_string(),
            serde_json::json!({}),
            Some("toolu_claude".to_string()),
            Some("claude-signature".to_string()),
        )
        .with_provenance(Some(ReasoningProvenance {
            protocol: ReasoningProtocol::AnthropicThinking,
            model: Some("claude-sonnet".to_string()),
        }));
        Arc::new(vec![
            Message::new(MessageRole::User, MessageContent::Text("run".into())),
            Message::new(
                MessageRole::Tool,
                MessageContent::ToolCalls(MessageContentToolCalls::new(
                    vec![ToolResult::new(call, serde_json::json!({"ok": true}))],
                    String::new(),
                    Some("claude thought".to_string()),
                )),
            ),
        ])
    }

    fn build_provider_switch_body(
        client: &dyn Client,
        messages: Vec<harnx_core::message::Message>,
    ) -> Result<serde_json::Value> {
        use harnx_core::api_types::ChatCompletionsData;
        use std::collections::HashMap;

        let data = ChatCompletionsData {
            messages,
            temperature: None,
            top_p: None,
            functions: None,
            stream: false,
            attachments_dir: None,
        };
        match client.model().client_name() {
            "claude" => harnx_client::claude::claude_build_chat_completions_body(
                data,
                client.model(),
                &HashMap::new(),
            ),
            "gemini" => harnx_client::vertexai::gemini_build_chat_completions_body(
                data,
                client.model(),
                HashMap::new(),
            ),
            other => anyhow::bail!("unexpected provider {other}"),
        }
    }

    type RetryResult = Result<(String, Option<String>, Vec<ToolCall>, CompletionTokenUsage)>;
    type BuiltBodies = Arc<parking_lot::Mutex<Vec<(String, serde_json::Value)>>>;

    async fn run_rate_limit_fallback(input: &mut Input) -> (RetryResult, BuiltBodies) {
        let history = provider_switch_history();
        let built_bodies: BuiltBodies = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let closure_bodies = built_bodies.clone();
        let result = harnx_engine::retry::call_with_retry_and_fallback_custom(
            input,
            &provider_switch_context(),
            create_abort_signal(),
            move |_, client, _| {
                let history = history.clone();
                let built_bodies = closure_bodies.clone();
                Box::pin(async move {
                    let provider = client.model().client_name().to_string();
                    let body = build_provider_switch_body(client, history.as_ref().clone())?;
                    built_bodies.lock().push((provider.clone(), body));
                    if provider == "claude" {
                        Err(LlmError {
                            status: 429,
                            message: "rate limited".to_string(),
                            retry_after: None,
                        }
                        .into())
                    } else {
                        Ok((
                            "ok".to_string(),
                            None,
                            Vec::new(),
                            CompletionTokenUsage::default(),
                        ))
                    }
                })
            },
        )
        .await;
        (result, built_bodies)
    }
    #[tokio::test]
    async fn rate_limit_fallback_builds_import_handled_body_with_nonempty_history() {
        let config = make_config();
        let mut input = provider_switch_input(&config);
        let (result, built_bodies) = run_rate_limit_fallback(&mut input).await;
        assert!(result.is_ok());

        let bodies = built_bodies.lock();
        assert_eq!(bodies.len(), 2);
        let primary = &bodies[0].1;
        assert!(primary.to_string().contains("claude-signature"));
        let fallback = &bodies[1].1;
        assert_eq!(bodies[1].0, "gemini");
        assert!(!fallback.to_string().contains("claude-signature"));
        assert!(!fallback.to_string().contains("claude thought"));
        let function_call = fallback["contents"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|content| content["parts"].as_array().unwrap())
            .find(|part| part["functionCall"].is_object())
            .unwrap();
        assert_eq!(
            function_call["thoughtSignature"],
            harnx_client::vertexai::GEMINI_IMPORTED_HISTORY_PLACEHOLDER
        );
    }

    #[tokio::test]
    async fn unrelated_bad_request_stops_before_fallback_builder() {
        use harnx_core::api_types::ChatCompletionsData;
        use harnx_core::message::{Message, MessageContent, MessageRole};
        use std::collections::HashMap;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let config = make_config();
        let mut input = provider_switch_input(&config);
        let attempts = Arc::new(AtomicUsize::new(0));
        let closure_attempts = attempts.clone();
        let result = harnx_engine::retry::call_with_retry_and_fallback_custom(
            &mut input,
            &provider_switch_context(),
            create_abort_signal(),
            move |_, client, _| {
                let attempts = closure_attempts.clone();
                Box::pin(async move {
                    attempts.fetch_add(1, Ordering::SeqCst);
                    let data = ChatCompletionsData {
                        messages: vec![Message::new(
                            MessageRole::User,
                            MessageContent::Text("request".into()),
                        )],
                        temperature: None,
                        top_p: None,
                        functions: None,
                        stream: false,
                        attachments_dir: None,
                    };
                    let _body = harnx_client::claude::claude_build_chat_completions_body(
                        data,
                        client.model(),
                        &HashMap::new(),
                    )?;
                    Err(LlmError {
                        status: 400,
                        message: "unrelated malformed parameter".to_string(),
                        retry_after: None,
                    }
                    .into())
                })
            },
        )
        .await;
        let error = result.unwrap_err();
        assert_eq!(find_llm_error(&error).unwrap().status, 400);
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        assert_eq!(input.agent().model().client_name(), "claude");
    }

    /// One call through the production call path (`default_call_fn`) against
    /// a mock that returns `turn`.
    async fn call_once(turn: MockTurnBuilder, stream: bool, output_guard: bool) -> Result<String> {
        let mock = Arc::new(MockClient::builder().add_turn(turn.build()).build());
        let _guard = TestStateGuard::new(Some(mock)).await;
        let config = make_config();
        config.write().stream = stream;
        config.write().loop_detection.output = output_guard;
        let mut input = make_input(&config);
        let client = crate::config::input::create_client(&input, &config).unwrap();
        default_call_fn(&mut input, client.as_ref(), &config, create_abort_signal())
            .await
            .map(|(text, ..)| text)
    }

    #[tokio::test]
    async fn a_repeating_response_fails_on_both_paths_unless_disabled() {
        let looping = || MockTurnBuilder::new().add_text_chunk("again ".repeat(600));
        for stream in [false, true] {
            let err = call_once(looping(), stream, true)
                .await
                .expect_err("a repeating reply fails");
            assert!(
                harnx_core::loop_guard::find_repetitive_output(&err).is_some(),
                "stream={stream}: {err:#}"
            );
            assert!(
                call_once(looping(), stream, false).await.is_ok(),
                "stream={stream}"
            );
            let normal = MockTurnBuilder::new().add_text_chunk("a normal reply");
            assert!(
                call_once(normal, stream, true).await.is_ok(),
                "stream={stream}"
            );
        }
    }

    #[tokio::test]
    async fn a_repeating_non_streamed_thought_is_caught_as_thinking() {
        let turn = MockTurnBuilder::new().output(harnx_client::ChatCompletionsOutput {
            text: "fine".into(),
            thought: Some("hmm ".repeat(700)),
            ..Default::default()
        });
        let err = call_once(turn, false, true)
            .await
            .expect_err("thinking loop");
        let repeat = harnx_core::loop_guard::find_repetitive_output(&err).expect("a repeat");
        assert_eq!(
            repeat.channel,
            harnx_core::loop_guard::OutputChannel::Thinking
        );
    }

    type Calls = Arc<parking_lot::Mutex<Vec<(String, Option<String>)>>>;

    fn single_model_input(config: &GlobalConfig) -> Input {
        let mut input = provider_switch_input(config);
        input.agent_mut().set_model_fallbacks(Vec::new());
        input
    }

    /// How one call of a scripted model ends.
    #[derive(Clone, Copy)]
    enum Reply {
        Repeats,
        Unavailable,
        Fine,
    }

    fn scripted_result(reply: Reply) -> RetryResult {
        match reply {
            Reply::Repeats => Err(
                anyhow::Error::new(harnx_core::loop_guard::RepetitiveOutput {
                    channel: harnx_core::loop_guard::OutputChannel::Answer,
                    unit: "again ".into(),
                })
                .context("Failed to call chat-completions api"),
            ),
            Reply::Unavailable => Err(LlmError {
                status: 503,
                message: "unavailable".to_string(),
                retry_after: None,
            }
            .into()),
            Reply::Fine => Ok((
                "ok".to_string(),
                None,
                Vec::new(),
                CompletionTokenUsage::default(),
            )),
        }
    }

    /// Run the engine's retry loop where `script(provider, call_index)`
    /// decides how each call ends. Records the provider and the note each
    /// call was sent with.
    async fn run_scripted<S>(
        input: &mut Input,
        abort: AbortSignal,
        script: S,
    ) -> (RetryResult, Calls, TurnContext)
    where
        S: Fn(&str, usize) -> Reply + Copy + Send + Sync + 'static,
    {
        let ctx = provider_switch_context();
        let calls: Calls = Arc::default();
        let seen = calls.clone();
        let result = harnx_engine::retry::call_with_retry_and_fallback_custom(
            input,
            &ctx,
            abort,
            move |input, client, _| {
                let seen = seen.clone();
                let provider = client.model().client_name().to_string();
                let note = input.transient_note.clone();
                Box::pin(async move {
                    let index = seen.lock().len();
                    seen.lock().push((provider.clone(), note));
                    scripted_result(script(&provider, index))
                })
            },
        )
        .await;
        (result, calls, ctx)
    }

    /// `run_scripted` for a model whose every call either repeats or
    /// answers, as `repeats(provider, call_index)` says.
    async fn run_repeating(
        input: &mut Input,
        abort: AbortSignal,
        repeats: fn(&str, usize) -> bool,
    ) -> (RetryResult, Calls, TurnContext) {
        run_scripted(input, abort, move |provider, index| {
            if repeats(provider, index) {
                Reply::Repeats
            } else {
                Reply::Fine
            }
        })
        .await
    }

    fn on_cooldown(ctx: &TurnContext, model_id: &str) -> bool {
        ctx.model_cooldowns.lock().is_on_cooldown(model_id)
    }

    #[tokio::test]
    async fn a_repeat_is_retried_once_with_a_note_on_the_same_model() {
        let config = make_config();
        let mut input = provider_switch_input(&config);
        let (result, calls, ctx) =
            run_repeating(&mut input, create_abort_signal(), |_, index| index == 0).await;
        assert!(result.is_ok());
        let calls = calls.lock();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0], ("claude".to_string(), None));
        assert_eq!(calls[1].0, "claude");
        assert!(calls[1]
            .1
            .as_deref()
            .unwrap()
            .starts_with("[harnx] Your previous reply was stopped"));
        assert_eq!(input.transient_note, None, "a success clears the note");
        assert!(!on_cooldown(&ctx, "claude:claude-sonnet"));
    }

    #[tokio::test]
    async fn a_second_repeat_moves_to_the_fallback_without_cooldown() {
        let config = make_config();
        let mut input = provider_switch_input(&config);
        let (result, calls, ctx) =
            run_repeating(&mut input, create_abort_signal(), |provider, _| {
                provider == "claude"
            })
            .await;
        assert!(result.is_ok());
        let calls = calls.lock();
        let providers: Vec<&str> = calls
            .iter()
            .map(|(provider, _)| provider.as_str())
            .collect();
        assert_eq!(providers, ["claude", "claude", "gemini"]);
        assert!(calls[2].1.is_some(), "the fallback gets the note too");
        assert!(!on_cooldown(&ctx, "claude:claude-sonnet"));
    }

    #[tokio::test]
    async fn repeats_on_every_model_end_the_turn_with_a_repetition_stop() {
        let config = make_config();
        let mut input = provider_switch_input(&config);
        let (result, calls, ctx) =
            run_repeating(&mut input, create_abort_signal(), |_, _| true).await;
        let err = result.expect_err("every model repeated");
        let terminal =
            harnx_core::loop_guard::parse_repetition_terminal(&format!("{err:#}")).unwrap();
        assert_eq!(
            terminal.source,
            harnx_core::loop_guard::RepetitionSource::Answer
        );
        assert_eq!(
            harnx_core::loop_guard::repetition_stop_sentence(&err).as_deref(),
            Some("Stopped: the model's reply kept repeating the same text.")
        );
        assert_eq!(calls.lock().len(), 4, "two calls per model");
        assert!(!on_cooldown(&ctx, "claude:claude-sonnet"));
        assert!(!on_cooldown(&ctx, "gemini:gemini-2.5-pro"));
    }

    #[tokio::test]
    async fn a_model_without_fallbacks_stops_after_its_one_retry() {
        let config = make_config();
        let mut input = single_model_input(&config);
        let (result, calls, _) =
            run_repeating(&mut input, create_abort_signal(), |_, _| true).await;
        let err = result.expect_err("no model left");
        assert!(harnx_core::loop_guard::repetition_stop_sentence(&err).is_some());
        assert_eq!(calls.lock().len(), 2);
    }

    #[tokio::test]
    async fn a_model_gets_the_note_retry_once_across_backoff_rounds() {
        // The note retry fails with a retryable error, so the next round
        // calls the model again. Its reply repeats once more, and that moves
        // on to the fallback instead of earning a second note retry.
        let config = make_config();
        let mut input = input_with_attempts(&config, 2);
        let script = |_: &str, index: usize| match index {
            0 | 2 => Reply::Repeats,
            1 => Reply::Unavailable,
            _ => Reply::Fine,
        };
        let (result, calls, _) = run_scripted(&mut input, create_abort_signal(), script).await;
        assert!(result.is_ok());
        let calls = calls.lock();
        let providers: Vec<&str> = calls
            .iter()
            .map(|(provider, _)| provider.as_str())
            .collect();
        assert_eq!(providers, ["claude", "claude", "claude", "gemini"]);
        let noted: Vec<bool> = calls.iter().map(|(_, note)| note.is_some()).collect();
        assert_eq!(noted, [false, true, true, true]);
    }

    #[tokio::test]
    async fn a_cancelled_turn_gets_no_retry() {
        let config = make_config();
        let mut input = single_model_input(&config);
        let abort = create_abort_signal();
        abort.set_ctrlc();
        let (result, calls, _) = run_repeating(&mut input, abort, |_, _| true).await;
        assert!(result.is_err());
        assert_eq!(*calls.lock(), [("claude".to_string(), None)]);
    }

    #[tokio::test]
    async fn a_note_left_by_a_failed_call_is_not_sent_by_the_next_call() {
        let config = make_config();
        let mut input = provider_switch_input(&config);
        let (result, ..) = run_repeating(&mut input, create_abort_signal(), |_, _| true).await;
        assert!(result.is_err());
        assert!(
            input.transient_note.is_some(),
            "a call that failed on every model leaves its note on the input"
        );

        let (result, calls, _) =
            run_repeating(&mut input, create_abort_signal(), |_, _| false).await;
        assert!(result.is_ok());
        assert_eq!(
            calls.lock()[0].1,
            None,
            "the next call starts without the note"
        );
    }

    #[tokio::test]
    async fn the_retried_request_carries_the_note_on_both_paths() {
        for stream in [false, true] {
            let mock = Arc::new(
                MockClient::builder()
                    .add_turn(
                        MockTurnBuilder::new()
                            .add_text_chunk("again ".repeat(600))
                            .build(),
                    )
                    .add_turn(MockTurnBuilder::new().add_text_chunk("fine").build())
                    .build(),
            );
            let _guard = TestStateGuard::new(Some(mock.clone())).await;
            let config = make_config();
            config.write().stream = stream;
            let mut input = make_input(&config);
            let (text, ..) =
                call_with_retry_and_fallback(&mut input, &config, create_abort_signal())
                    .await
                    .unwrap_or_else(|err| panic!("stream={stream}: {err:#}"));
            assert_eq!(text, "fine", "stream={stream}");

            let history = mock.conversation_history();
            let last_messages: Vec<String> = history
                .conversation_history
                .iter()
                .map(|request| request.messages.last().unwrap().content.to_text())
                .collect();
            assert_eq!(last_messages.len(), 2, "stream={stream}");
            assert_eq!(last_messages[0], "hello", "stream={stream}");
            assert!(
                last_messages[1].starts_with("[harnx] Your previous reply was stopped"),
                "stream={stream}: {}",
                last_messages[1]
            );
        }
    }
}
