//! Preflight compaction runs once per tool round, before preparing the next model request.
//!
//! The shared agent loop calls `preflight` from `prepare_round_input`, which runs
//! after tool results are merged and before `before_chat_completion` persists the
//! input cursor. Compaction never fires for fresh user input (`tool_calls.is_none()`)
//! or sessionless inputs. This ordering matters: compacting after input preparation
//! would invalidate `session_input_start`.
use super::*;
use crate::config::session_ops_compaction::SummarySource;
use harnx_core::event::{AgentEvent, SessionEvent};
use harnx_core::model::Model;

pub(super) async fn preflight(ctx: &AgentLoopContext, input: &mut Input) -> Result<()> {
    // Taken before anything else so a request fires at most once, even when
    // this round doesn't compact.
    let agent_request = input.agent_compaction.take();
    if input.tool_calls.is_none() || !input.with_session() {
        return Ok(());
    }
    ctx.check_generation("before-compaction")?;
    if let Some(request) = agent_request {
        // One attempt per preflight: the agent's request replaces the
        // threshold check. If the request is still too large afterwards,
        // overflow recovery handles it as usual.
        if let Err(error) = compact_on_agent_request(ctx, &request, input.agent().model()).await {
            ctx.check_generation("compaction-failed")?;
            log::warn!(
                "Agent-requested compaction failed; continuing with uncompacted history: {error:#}"
            );
        }
        return ctx.check_generation("after-compaction");
    }
    if request_needs_compaction(&ctx.config, input)? {
        if let Err(error) = compact_in_turn(ctx, input.agent().model()).await {
            ctx.check_generation("compaction-failed")?;
            // The estimate has headroom; a failed summarizer doesn't prove the
            // main request won't fit. Provider overflow recovery stays strict.
            log::warn!(
                "Preflight compaction failed; continuing with uncompacted history: {error:#}"
            );
        }
        ctx.check_generation("after-compaction")?;
    }
    Ok(())
}

/// The hard compaction threshold for `input`'s agent, as preflight applies it:
/// session override, then the agent's setting, then the global default,
/// capped by the model's input limit. `None` without a session. Also resolves
/// `input.resolved_tools`, which the request estimate counts.
pub(crate) fn hard_threshold(config: &GlobalConfig, input: &mut Input) -> Option<usize> {
    let guard = config.read();
    let session = guard.session.as_ref()?;
    input.resolved_tools = guard.select_tools(input.agent());
    Some(harnx_core::session::effective_compress_threshold(
        input.agent().model(),
        session.compress_threshold,
        input
            .agent()
            .compress_threshold()
            .unwrap_or_else(|| guard.default_compress_threshold()),
    ))
}

/// Size of the request `input` would send now: the provider-anchored count
/// from the last response plus an estimate of what changed since, or the
/// estimate alone without an anchor. Returns `(tokens, estimate)`.
pub(crate) fn request_tokens(config: &GlobalConfig, input: &Input) -> Result<(usize, usize)> {
    let size = measure_request(config, input)?;
    Ok((size.tokens, size.estimate))
}

/// The request `input` would send now and its size, measured as
/// [`request_tokens`] does.
pub(crate) struct RequestSize {
    pub tokens: usize,
    /// Byte-derived estimate of the whole request.
    pub estimate: usize,
    pub messages: Vec<harnx_core::message::Message>,
}

pub(crate) fn measure_request(config: &GlobalConfig, input: &Input) -> Result<RequestSize> {
    let mut messages = crate::config::input::build_messages(input, config)?;
    crate::client::patch_messages(&mut messages, input.agent().model());
    let tools =
        harnx_core::tool_prompt::model_tools(input.resolved_tools.as_deref().unwrap_or_default());
    let estimate = input
        .agent()
        .model()
        .estimate_request_tokens(&messages, &tools);
    let tokens = config
        .read()
        .session
        .as_ref()
        .and_then(|session| session.context_tokens.as_ref())
        .and_then(|count| count.request_tokens(input.agent().model(), estimate))
        .unwrap_or(estimate);
    Ok(RequestSize {
        tokens,
        estimate,
        messages,
    })
}

pub(super) fn request_needs_compaction(config: &GlobalConfig, input: &mut Input) -> Result<bool> {
    let threshold = match hard_threshold(config, input) {
        None | Some(0) => return Ok(false),
        Some(threshold) => threshold,
    };
    let (tokens, _) = request_tokens(config, input)?;
    Ok(tokens > threshold)
}

/// Index in `messages` of the `ToolCalls` message holding call `tool_call_id`.
pub(crate) fn tool_round_index(
    messages: &[harnx_core::message::Message],
    tool_call_id: &str,
) -> Option<usize> {
    messages.iter().rposition(|message| {
        matches!(&message.content, harnx_core::message::MessageContent::ToolCalls(calls)
            if calls
                .tool_results
                .iter()
                .any(|result| result.call.id.as_deref() == Some(tool_call_id)))
    })
}

/// Await the ordinary compaction path and emit the same lifecycle as maintenance.
/// Overflow recovery uses `compact_preserving` for already prepared input.
/// `model` is the one the next request goes to, which can be a fallback.
pub(super) async fn compact_in_turn(ctx: &AgentLoopContext, model: &Model) -> Result<()> {
    compact_preserving(ctx, None, model).await
}

pub(super) async fn compact_preserving(
    ctx: &AgentLoopContext,
    protected_from: Option<usize>,
    model: &Model,
) -> Result<()> {
    let Some(flight) = CompactionFlight::begin(&ctx.config) else {
        anyhow::ensure!(
            protected_from.is_none(),
            "session compaction already in progress during overflow recovery"
        );
        return Ok(());
    };
    flight
        .run(ctx, SummarySource::SUMMARIZER, protected_from, model)
        .await
}

/// Compact on an agent's request, keeping the compact call's round, through
/// the same pipeline, single-flight guard and Started/Completed/Failed events
/// as threshold compaction. Notes mode makes no model request: the summary is
/// a pointer to the kept compact call. Summarize mode runs the compaction
/// agent and appends that pointer.
///
/// The round is looked up while holding the flight, so no other compaction
/// can move it in between. A round that has gone from the session (swapped
/// or compacted meanwhile) fails after the started event like any other
/// attempt. Errors without any event when another compaction is in flight;
/// the caller decides whether a failure is fatal (preflight treats it as
/// best-effort).
pub(super) async fn compact_on_agent_request(
    ctx: &AgentLoopContext,
    request: &harnx_core::tool::AgentCompactRequest,
    model: &Model,
) -> Result<()> {
    let Some(flight) = CompactionFlight::begin(&ctx.config) else {
        // No failed event here: the running compaction owns the lifecycle, and
        // a CompactingFailed now would mark the session idle in the TUI while
        // that compaction is still going. The caller logs the warning.
        anyhow::bail!("session compaction already in progress");
    };
    let Some(protected_from) = flight.round_index(&request.tool_call_id) else {
        return flight.fail(anyhow::anyhow!(
            "the compact call {} is no longer in the session",
            request.tool_call_id
        ));
    };
    let summary = SummarySource::agent_request(request.mode, &request.tool_call_id);
    flight.run(ctx, summary, Some(protected_from), model).await
}

struct CompactionFlight<'a> {
    config: &'a GlobalConfig,
    session_id: String,
    message_count: usize,
}

impl<'a> CompactionFlight<'a> {
    fn begin(config: &'a GlobalConfig) -> Option<Self> {
        let mut guard = config.write();
        let session = guard.session.as_mut()?;
        if session.compressing() {
            return None;
        }
        session.set_compressing(true);
        let flight = Self {
            config,
            session_id: session.id.clone(),
            message_count: session.messages.len(),
        };
        drop(guard);
        harnx_core::sink::emit_agent_event(AgentEvent::Session(SessionEvent::CompactingStarted {
            compaction_id: None,
        }));
        Some(flight)
    }

    /// Compact while holding the flight, stopping at the turn's abort signal,
    /// and emit the outcome event. Dropping the flight afterwards clears
    /// `compressing`.
    async fn run(
        self,
        ctx: &AgentLoopContext,
        summary: SummarySource,
        protected_from: Option<usize>,
        model: &Model,
    ) -> Result<()> {
        let started = std::time::Instant::now();
        let result = tokio::select! {
            biased;
            _ = harnx_core::abort::wait_abort_signal(&ctx.abort_signal) => Err(anyhow::anyhow!("interrupted by user")),
            result = Box::pin(Config::compact_session_with(&ctx.config, summary, protected_from, Some(model))) => result,
        };
        Config::handle_compaction_result(&result, started, self.message_count, None);
        result
    }

    /// Index of the `ToolCalls` message holding `tool_call_id` in the flight's
    /// session, if that session is still active and still has the call.
    fn round_index(&self, tool_call_id: &str) -> Option<usize> {
        let guard = self.config.read();
        let session = guard.session.as_ref().filter(|s| s.id == self.session_id)?;
        tool_round_index(&session.messages, tool_call_id)
    }

    /// End the flight without compacting, emitting the failed event that
    /// pairs with the started one.
    fn fail(self, error: anyhow::Error) -> Result<()> {
        let result = Err(error);
        Config::handle_compaction_result(
            &result,
            std::time::Instant::now(),
            self.message_count,
            None,
        );
        result
    }
}

impl Drop for CompactionFlight<'_> {
    fn drop(&mut self) {
        let mut guard = self.config.write();
        if let Some(session) = guard.session.as_mut().filter(|s| s.id == self.session_id) {
            session.set_compressing(false);
        }
    }
}

#[cfg(test)]
mod tool_prompt_budget_tests {
    use super::*;
    use crate::config::{Config, ConfigLock};
    use harnx_core::{agent_config::AgentConfig, tool::ToolDeclaration, tool_prompt::ToolPrompt};

    #[test]
    fn preflight_counts_compact_definitions_and_shared_instructions() {
        let mut agent = AgentConfig::from_prompt("Coordinate");
        agent.set_use_tools(Some(vec!["helper_session_wait".into()]));
        let mut tool: ToolDeclaration = serde_json::from_value(serde_json::json!({
            "name": "helper_session_wait", "description": "repeated documentation ".repeat(1000),
            "parameters": {"type": "object"}
        }))
        .unwrap();
        tool.prompt = Some(ToolPrompt {
            server: "helpers".into(),
            template: "Shared instructions ".repeat(100),
            model_description: Some("Wait".into()),
            ..Default::default()
        });
        let mut config = Config {
            agent: Some(crate::config::Agent::new(agent.clone())),
            ..Default::default()
        };
        config.session = Some(crate::config::session::new(&config, "prompt-budget", None).unwrap());
        *config.nats_tool_declarations.write() = vec![tool];
        let config = Arc::new(ConfigLock::new(config));
        let mut input = Input::new("Work".into(), ("Work".into(), vec![]), agent);
        input.with_session = true;
        input.resolved_tools = config.read().select_tools(input.agent());
        let messages = crate::config::input::build_messages(&input, &config).unwrap();
        let full = input.resolved_tools.as_ref().unwrap();
        let compact = harnx_core::tool_prompt::model_tools(full);
        let model = input.agent().model();
        let estimated = model.estimate_request_tokens(&messages, &compact);
        assert!(model.estimate_request_tokens(&messages, full) > estimated);
        config.write().session.as_mut().unwrap().compress_threshold = Some(estimated);
        assert!(!request_needs_compaction(&config, &mut input).unwrap());
        config.write().session.as_mut().unwrap().compress_threshold = Some(estimated - 1);
        assert!(request_needs_compaction(&config, &mut input).unwrap());
    }
}
