use super::*;
use harnx_core::compaction_summary::append_recovery_note;
use std::io::Write;

use crate::utils::AbortSignal;

/// Rendered transcript of the messages to compact, plus the kept set, the
/// covered log-seq range `(from, to, count)`, and the session id.
#[cfg(test)]
type CompactionTranscript = (
    crate::config::compaction::Transcript,
    crate::config::compaction::KeepPlan,
    (Option<usize>, Option<usize>, usize),
    String,
);

/// The kept set, the covered log-seq range `(from, to, count)` and the session
/// id, plus the dropped messages rendered for the summarizer when it will run.
type CompactionSnapshot = (
    Option<crate::config::compaction::Transcript>,
    crate::config::compaction::KeepPlan,
    (Option<usize>, Option<usize>, usize),
    String,
);

/// Where a compaction's summary comes from. Everything else (planning the
/// kept set, the recovery note, the `Compress` entry and the re-logged kept
/// messages) is the same for every source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SummarySource {
    /// Ask the compaction agent to summarize the dropped messages, then append
    /// `trailer` after its summary when set.
    Summarizer { trailer: Option<String> },
    /// Use this text as the summary without any model request.
    Fixed(String),
}

impl SummarySource {
    /// The threshold, overflow and manual paths: the summarizer alone.
    pub(crate) const SUMMARIZER: Self = Self::Summarizer { trailer: None };

    /// An agent's own compaction request, made by the compact call with
    /// `tool_call_id`. Notes mode writes only a pointer to that call; summarize
    /// mode appends the same pointer after the compaction agent's summary.
    pub(crate) fn agent_request(
        mode: harnx_core::session::AgentCompactMode,
        tool_call_id: &str,
    ) -> Self {
        use crate::config::compaction::{agent_notes_pointer, agent_notes_summary};
        use harnx_core::session::AgentCompactMode;
        match mode {
            AgentCompactMode::Notes => Self::Fixed(agent_notes_summary(tool_call_id)),
            AgentCompactMode::Summarize => Self::Summarizer {
                trailer: Some(agent_notes_pointer(tool_call_id)),
            },
        }
    }
}

enum CompactionClaim {
    Claimed,
    AlreadyCompacting,
    NoSession,
}

pub(crate) async fn handle_compact_session_command(
    config: &GlobalConfig,
    abort_signal: &AbortSignal,
    local_worker: &tokio::sync::Mutex<Option<crate::local_orchestrator::LocalWorkerSupervisor>>,
    output: &mut (dyn Write + Send),
) -> Result<()> {
    // Determine if this is a NATS-backed session by checking if remote_agent is set
    // or if nats_servers are configured (mirrors logic in remote_nats_session).
    let is_nats_session = {
        let cfg = config.read();
        cfg.remote_agent.is_some() || !cfg.nats_servers.is_empty()
    };

    if is_nats_session {
        // For NATS-backed sessions, route through remote_nats_session.
        // If that fails (e.g., NATS connection error), emit the error.
        match remote_session_ops::worker_nats_session(config, local_worker, abort_signal).await {
            Ok(session) => emit_compaction_submit_result(
                session
                    .with_external_admission()
                    .request_compaction(None)
                    .await,
            ),
            Err(error) => {
                emit_compaction_submit_result(Err(error));
            }
        }
    } else {
        // Only fall back to local compaction for truly local (in-memory) sessions.
        compact_local_session(config, output).await?;
    }
    Ok(())
}

fn emit_compaction_submit_result(result: Result<crate::nats_session::CompactSubmit>) {
    use crate::nats_session::CompactSubmit;
    use harnx_core::event::{AgentEvent, SessionEvent};

    let event = match result {
        Ok(CompactSubmit::Submitted { .. }) => return,
        Ok(CompactSubmit::AlreadyInFlight { .. }) => SessionEvent::Generic {
            text: "Compaction already in progress".to_string(),
        },
        Ok(CompactSubmit::NothingToDo { outcome }) => SessionEvent::Generic {
            text: compact_outcome_message(outcome).to_string(),
        },
        Err(error) => SessionEvent::CompactingFailed {
            compaction_id: None,
            error: error.to_string(),
        },
    };
    harnx_core::sink::emit_agent_event(AgentEvent::Session(event));
}

fn compact_outcome_message(outcome: harnx_core::session::CompactOutcome) -> &'static str {
    use harnx_core::session::{CompactOutcome, UnchangedReason};

    match outcome {
        CompactOutcome::Compacted | CompactOutcome::Failed(_) => "Nothing to compact",
        CompactOutcome::Unchanged(UnchangedReason::NoUserMessages) => "No user messages to compact",
        CompactOutcome::Unchanged(UnchangedReason::NothingEligible) => {
            "Nothing eligible for compaction"
        }
        CompactOutcome::Unchanged(UnchangedReason::AlreadyCompacted) => "Session already compacted",
    }
}

async fn compact_local_session(
    config: &GlobalConfig,
    output: &mut (dyn Write + Send),
) -> Result<()> {
    use harnx_core::event::{AgentEvent, SessionEvent};
    use harnx_core::session::CompactOutcome;

    match claim_local_compaction(config) {
        CompactionClaim::NoSession => {
            writeln!(output, "No active session to compact.")?;
            return Ok(());
        }
        CompactionClaim::AlreadyCompacting => {
            writeln!(output, "Compaction already in progress.")?;
            return Ok(());
        }
        CompactionClaim::Claimed => {}
    }

    harnx_core::sink::emit_agent_event(AgentEvent::Session(SessionEvent::CompactingStarted {
        compaction_id: None,
    }));
    let result = Config::compact_session(config).await;
    if let Some(session) = config.write().session.as_mut() {
        session.set_compressing(false);
    }

    let event = match result {
        Ok(()) => SessionEvent::CompactingCompleted {
            compaction_id: None,
            outcome: CompactOutcome::Compacted,
        },
        Err(error) => match classify_compaction_error(&error) {
            CompactOutcome::Failed(_) => SessionEvent::CompactingFailed {
                compaction_id: None,
                error: error.to_string(),
            },
            outcome => SessionEvent::CompactingCompleted {
                compaction_id: None,
                outcome,
            },
        },
    };
    harnx_core::sink::emit_agent_event(AgentEvent::Session(event));
    Ok(())
}

fn claim_local_compaction(config: &GlobalConfig) -> CompactionClaim {
    match config.write().session.as_mut() {
        None => CompactionClaim::NoSession,
        Some(session) if session.compressing() => CompactionClaim::AlreadyCompacting,
        Some(session) => {
            session.set_compressing(true);
            CompactionClaim::Claimed
        }
    }
}

/// Classify a compaction error into an outcome for event emission.
/// Used by both the TUI command handler and the worker-side turn handler.
pub fn classify_compaction_error(err: &anyhow::Error) -> harnx_core::session::CompactOutcome {
    let msg = format!("{err:#}");
    if msg.contains("No need to compact") || msg.contains("no messages in the session") {
        harnx_core::session::CompactOutcome::Unchanged(
            harnx_core::session::UnchangedReason::NoUserMessages,
        )
    } else if msg.contains("Nothing to compact") {
        harnx_core::session::CompactOutcome::Unchanged(
            harnx_core::session::UnchangedReason::NothingEligible,
        )
    } else {
        harnx_core::session::CompactOutcome::Failed(msg)
    }
}

impl Config {
    /// Handle the outcome of a spawned `compact_session`: emit
    /// `CompactingCompleted` on success or `CompactingFailed` (with the full
    /// error cause chain) on failure. Routes through `event_sink` when `Some`,
    /// falling back to the global `emit_agent_event` otherwise — spawned tasks
    /// do not inherit the caller's task-local sink, so the owning turn captures
    /// it before spawning and passes it here.
    pub(crate) fn handle_compaction_result(
        result: &anyhow::Result<()>,
        started: std::time::Instant,
        msg_count: usize,
        event_sink: Option<&std::sync::Arc<dyn harnx_core::event::AgentEventSink>>,
    ) {
        let emit = |event| {
            if let Some(sink) = event_sink {
                sink.emit(event);
            } else {
                harnx_core::sink::emit_agent_event(event);
            }
        };

        match result {
            Ok(()) => {
                log::info!(
                    "compaction: completed in {:?} (messages_before={msg_count})",
                    started.elapsed()
                );
                emit(harnx_core::event::AgentEvent::Session(
                    harnx_core::event::SessionEvent::CompactingCompleted {
                        compaction_id: None,
                        outcome: harnx_core::session::CompactOutcome::Compacted,
                    },
                ));
            }
            Err(err) => {
                warn!(
                    "Failed to compact the session after {:?}: {err}",
                    started.elapsed()
                );
                emit(harnx_core::event::AgentEvent::Session(
                    harnx_core::event::SessionEvent::CompactingFailed {
                        compaction_id: None,
                        error: format!("{err:#}"),
                    },
                ));
            }
        }
    }

    pub fn maybe_compact_session(config: GlobalConfig) {
        let mut need_compact = false;
        let mut msg_count = 0usize;
        let mut already_compacting = false;
        {
            let mut config = config.write();
            let compress_threshold = config.default_compress_threshold();
            if let Some(session) = config.session.as_mut() {
                if session.need_compress(compress_threshold) {
                    already_compacting = session.compressing();
                    msg_count = session.messages.len();
                    session.set_compressing(true);
                    need_compact = true;
                }
            }
        };
        if !need_compact {
            return;
        }
        if already_compacting {
            log::warn!(
                "compaction: triggered while a previous compaction is still in \
                 progress (messages={msg_count}) — overlapping compaction tasks"
            );
        }
        log::info!("compaction: started (messages={msg_count})");
        let started = std::time::Instant::now();
        let compacting_session_id = config
            .read()
            .session
            .as_ref()
            .map(|session| session.id.clone());
        harnx_core::sink::emit_agent_event(harnx_core::event::AgentEvent::Session(
            harnx_core::event::SessionEvent::CompactingStarted {
                compaction_id: None,
            },
        ));
        let event_sink = harnx_core::sink::current_agent_event_sink();
        tokio::spawn(async move {
            let result =
                Config::with_maintenance_abort(&config, Config::compact_session(&config)).await;
            Self::handle_compaction_result(&result, started, msg_count, event_sink.as_ref());
            if let Some(compacting_session_id) = compacting_session_id.as_deref() {
                if let Some(session) = config.write().session.as_mut() {
                    if session.id == compacting_session_id {
                        session.set_compressing(false);
                    }
                }
            }
        });
    }

    pub async fn compact_session(config: &GlobalConfig) -> Result<()> {
        Self::compact_session_preserving(config, None).await
    }

    /// Overflow recovery protects input that was already persisted for this request.
    pub(crate) async fn compact_session_preserving(
        config: &GlobalConfig,
        protected_from: Option<usize>,
    ) -> Result<()> {
        Self::compact_session_with(config, SummarySource::SUMMARIZER, protected_from, None).await
    }

    /// The one compaction pipeline. `protected_from` keeps every message from
    /// that index on verbatim (overflow recovery's prepared input, or an agent's
    /// compact round); `summary` picks between the compaction agent and fixed
    /// text. The compaction agent's config still sets the keep budget either way,
    /// so both sources drop the same messages. `model` is the one the next
    /// request goes to, which the kept set must fit; `None` means the
    /// session's configured model.
    // qual:allow(iosp) — the pipeline reads as snapshot, recheck the session, summarize, apply; the two session-id guards bracket the summarizer await, and moving them into helpers would only relocate the early returns.
    pub(crate) async fn compact_session_with(
        config: &GlobalConfig,
        summary: SummarySource,
        protected_from: Option<usize>,
        model: Option<&harnx_core::model::Model>,
    ) -> Result<()> {
        Self::ensure_compactable(config)?;

        let summarizer_agent = Self::summarizer_agent(config);
        let params = crate::config::compaction::compaction_params(&summarizer_agent);

        let summarize = matches!(summary, SummarySource::Summarizer { .. });
        let (transcript, keep_plan, covered, session_id) =
            Self::build_compaction_snapshot(config, &params, protected_from, model, summarize)?;

        {
            let guard = config.read();
            let Some(session) = guard.session.as_ref() else {
                return Ok(());
            };
            if session.id != session_id {
                return Ok(());
            }
        }

        let summary = Self::resolve_summary(config, summary, transcript, summarizer_agent).await?;

        let summary_with_note = append_recovery_note(summary, covered);

        if !Self::apply_compaction_summary(config, &session_id, summary_with_note, keep_plan) {
            log::warn!("compaction skipped because the active session changed");
            return Ok(());
        }
        // A title still in flight leaves the refresh pending for the next
        // tool round or turn end.
        Self::maybe_generate_title_mid_loop(config.clone());

        Ok(())
    }

    /// The summary text: fixed, or the summarizer's answer for `transcript`
    /// with any trailer appended.
    async fn resolve_summary(
        config: &GlobalConfig,
        summary: SummarySource,
        transcript: Option<crate::config::compaction::Transcript>,
        summarizer_agent: harnx_core::agent_config::AgentConfig,
    ) -> Result<String> {
        let trailer = match summary {
            SummarySource::Fixed(text) => return Ok(text),
            SummarySource::Summarizer { trailer } => trailer,
        };
        let transcript = transcript.context("compaction transcript was not rendered")?;
        let summary =
            crate::config::compaction::fetch_summary(transcript, summarizer_agent, config).await?;
        Ok(match trailer {
            Some(trailer) => format!("{summary}\n\n{trailer}"),
            None => summary,
        })
    }

    /// The compaction agent's config, or the default summarizer's. Its
    /// settings fix the keep budget for every compaction.
    fn summarizer_agent(config: &GlobalConfig) -> harnx_core::agent_config::AgentConfig {
        match Self::resolve_compaction_agent(config) {
            Some(agent) => agent.into_config(),
            None => harnx_core::agent_config::AgentConfig::from_prompt(
                crate::config::compaction::DEFAULT_COMPACT_SYSTEM_PROMPT,
            ),
        }
    }

    /// What compacting now while keeping every message from `protected_from`
    /// on would free: the number of messages dropped, and the estimated
    /// tokens freed. Plans exactly as [`Self::compact_session_with`] does, so
    /// an agent's compact call can be refused when it would free little.
    /// `notes_call_id` is set for a notes-mode agent request: its summary,
    /// a short pointer to that compact call, is known up front, so the tokens
    /// it saves over the current summary count as freed too.
    pub(crate) fn compaction_reclaim(
        config: &GlobalConfig,
        protected_from: usize,
        notes_call_id: Option<&str>,
    ) -> Result<(usize, usize)> {
        let new_summary = notes_call_id.map(crate::config::compaction::agent_notes_summary);
        let params = crate::config::compaction::compaction_params(&Self::summarizer_agent(config));
        let guard = config.read();
        let session = guard.session.as_ref().context("No session")?;
        let model = session.answering_model().clone();
        let threshold = harnx_core::session::effective_compress_threshold(
            &model,
            session.compress_threshold,
            guard.default_compress_threshold(),
        );
        let keep_plan = crate::config::compaction::plan_compaction(
            &session.messages,
            &model,
            &params,
            threshold,
        )
        .protect_suffix(Some(protected_from));
        let dropped = (0..session.messages.len())
            .filter(|i| !keep_plan.contains(*i))
            .count();
        let freed = freed_tokens(
            &model,
            &session.messages,
            |i| keep_plan.contains(i),
            new_summary.as_deref(),
            session.compaction_summary.as_deref(),
        );
        Ok((dropped, freed))
    }

    /// Validate that the current session exists and has user messages to compact.
    fn ensure_compactable(config: &GlobalConfig) -> Result<()> {
        let guard = config.read();
        let session = guard.session.as_ref().context("No session")?;
        if !session.has_user_messages() {
            bail!("No need to compact since there are no messages in the session");
        }
        Ok(())
    }

    /// Write the compaction summary back into the session, but only if the
    /// active session is still the one we compacted (it may have been swapped).
    /// Returns whether the summary was applied.
    ///
    /// The `Compress` marker and the re-logged kept messages are one NATS append
    /// each, so they are written between two short guards rather than under
    /// one. Nothing else appends to the session meanwhile: compaction is
    /// single-flight through `compressing`, and the worker holds the next
    /// turn until it clears. There is no `.await` in here either, so
    /// cancelling the compaction task cannot stop it halfway.
    pub(crate) fn apply_compaction_summary(
        config: &GlobalConfig,
        session_id: &str,
        summary_with_note: String,
        keep_plan: crate::config::compaction::KeepPlan,
    ) -> bool {
        let log = {
            let guard = config.read();
            let Some(session) = guard.session.as_ref().filter(|s| s.id == session_id) else {
                return false;
            };
            crate::config::session::CompactionLog::plan(session, summary_with_note, keep_plan)
        };
        let appended = log.append();
        let mut guard = config.write();
        let Some(session) = guard.session.as_mut().filter(|s| s.id == session_id) else {
            log::warn!("compaction persisted for session {session_id}, which is no longer active");
            return false;
        };
        appended.apply(session);
        // The title was drawn from the transcript compaction just replaced,
        // and token growth is now measured from a smaller context.
        session.title_refresh_pending = true;
        guard.discontinuous_last_message();
        true
    }

    /// Resolve the configured `compaction_agent` (if any) for the active agent,
    /// applying package-relative name resolution and variable interpolation.
    /// Returns `None` (use the default compaction prompt) when not configured or
    /// when the agent fails to load/resolve.
    fn resolve_compaction_agent(config: &GlobalConfig) -> Option<crate::config::agent::Agent> {
        let active_agent_name = config.read().extract_agent().name().to_string();
        let active_pkg = harnx_core::package_namespace::pkg_from_qualified(&active_agent_name);
        let name = config
            .read()
            .extract_agent()
            .compaction_agent()
            .map(str::to_owned)?;

        let resolved_name =
            harnx_core::package_namespace::resolve_package_relative_name(&name, active_pkg);
        let loaded = config
            .read()
            .retrieve_agent(&resolved_name)
            .and_then(|mut agent| Self::resolve_agent_skills(&mut agent).map(|()| agent));
        match loaded {
            Ok(mut compaction_agent) => {
                if let Err(e) = self::agent::resolve_variables(&mut compaction_agent) {
                    warn!("Failed to resolve variables for compaction_agent '{name}': {e}");
                }
                Some(compaction_agent)
            }
            Err(e) => {
                warn!(
                    "Failed to load compaction_agent '{name}': {e}; falling back to default compaction"
                );
                None
            }
        }
    }

    /// Plan the kept set and render its dropped complement, along with the
    /// covered log-seq range and session id.
    #[cfg(test)]
    fn build_compaction_transcript_preserving(
        config: &GlobalConfig,
        params: &crate::config::compaction::CompactionParams,
        protected_from: Option<usize>,
    ) -> Result<CompactionTranscript> {
        let (transcript, keep_plan, covered, session_id) =
            Self::build_compaction_snapshot(config, params, protected_from, None, true)?;
        let transcript = transcript.context("transcript rendered on request")?;
        Ok((transcript, keep_plan, covered, session_id))
    }

    /// Plan the kept set from one session snapshot, with the covered log-seq
    /// range and session id. Renders the dropped complement for the summarizer
    /// only when `render` is set; fixed-text summaries skip that work.
    fn build_compaction_snapshot(
        config: &GlobalConfig,
        params: &crate::config::compaction::CompactionParams,
        protected_from: Option<usize>,
        model: Option<&harnx_core::model::Model>,
        render: bool,
    ) -> Result<CompactionSnapshot> {
        let guard = config.read();
        let session = guard.session.as_ref().context("No session")?;
        let session_id = session.id.clone();
        let model = model.unwrap_or(session.model()).clone();
        let threshold = harnx_core::session::effective_compress_threshold(
            &model,
            session.compress_threshold,
            guard.default_compress_threshold(),
        );
        let keep_plan = crate::config::compaction::plan_compaction(
            &session.messages,
            &model,
            params,
            threshold,
        )
        .protect_suffix(protected_from);
        let compacted_count = session.messages.len() - keep_plan.kept_count(session.messages.len());
        // A protected first input may be the only active message while an old
        // summary still fills the window. Recovery can shrink that summary alone.
        let resummarize = protected_from.is_some()
            && session
                .compaction_summary
                .as_ref()
                .is_some_and(|summary| !summary.is_empty());
        if compacted_count == 0 && !resummarize {
            bail!("Nothing to compact");
        }
        let compacted_msgs = session
            .messages
            .iter()
            .enumerate()
            .filter(|(i, _)| !keep_plan.contains(*i))
            .map(|(_, message)| message);
        // Keep prior context in the same snapshot and budget as the dropped messages.
        let transcript = render.then(|| {
            crate::config::compaction::Transcript::new(
                compacted_msgs.clone(),
                params.tool_output_max_chars,
                session.compaction_summary.as_deref(),
            )
            .with_kept(
                keep_plan
                    .kept_indices(session.messages.len())
                    .into_iter()
                    .map(|index| &session.messages[index]),
            )
        });
        let from = compacted_msgs.clone().filter_map(|m| m.log_seq).min();
        let to = compacted_msgs.filter_map(|m| m.log_seq).max();
        Ok((
            transcript,
            keep_plan,
            (from, to, compacted_count),
            session_id,
        ))
    }
}

impl Config {
    pub(crate) async fn with_maintenance_abort<T>(
        config: &GlobalConfig,
        future: impl std::future::Future<Output = Result<T>>,
    ) -> Result<T> {
        let signal = config.read().maintenance_abort.clone();
        let Some(signal) = signal else {
            return future.await;
        };
        tokio::select! {
            biased;
            _ = harnx_core::abort::wait_abort_signal(&signal) => anyhow::bail!("session maintenance cancelled"),
            result = future => result,
        }
    }
}

/// Tokens a compaction frees: what the history's share of the request
/// estimate loses when only the messages `keep` accepts remain, plus the
/// `current` summary, less the `new` summary that replaces it. A replacement
/// that isn't known yet (summarize mode) is left out, along with the summary
/// it replaces. Clamped at zero only once, so a replacement larger than what
/// it frees isn't hidden.
///
/// Measuring the history before and after (rather than the dropped messages
/// alone) keeps each message's tail status and the model's image handling the
/// same as the request estimate's.
fn freed_tokens(
    model: &harnx_core::model::Model,
    messages: &[harnx_core::message::Message],
    keep: impl Fn(usize) -> bool,
    new: Option<&str>,
    current: Option<&str>,
) -> usize {
    let kept: Vec<_> = messages
        .iter()
        .enumerate()
        .filter(|(i, _)| keep(*i))
        .map(|(_, message)| message.clone())
        .collect();
    let dropped = request_messages_tokens(model, messages.to_vec())
        .saturating_sub(request_messages_tokens(model, kept));
    let Some(new) = new else {
        return dropped;
    };
    let current = current.map_or(0, harnx_core::text::estimate_context_token_length);
    dropped
        .saturating_add(current)
        .saturating_sub(harnx_core::text::estimate_context_token_length(new))
}

/// The tokens `messages` add to a request estimate: patched for `model` as a
/// request is (so a non-vision model's images are stripped), then counted as
/// [`harnx_core::model::Model::estimate_request_tokens`] counts messages.
fn request_messages_tokens(
    model: &harnx_core::model::Model,
    mut messages: Vec<harnx_core::message::Message>,
) -> usize {
    crate::client::message::patch_messages_quietly(&mut messages, model);
    model.messages_tokens_with_images(&messages)
}

#[cfg(test)]
mod tests {
    use super::*;
    use harnx_core::event::{AgentEvent, AgentEventSink, SessionEvent};
    use std::sync::{Arc, Mutex};

    fn threshold_test_config(limit: Option<usize>, configured: Option<usize>) -> GlobalConfig {
        use harnx_core::message::{Message, MessageContent, MessageRole};
        let mut config = Config::default();
        let mut session = crate::config::session::new(&config, "threshold", None).unwrap();
        session.model.data_mut().max_input_tokens = limit;
        session.compress_threshold = configured;
        session.messages = vec![
            Message::new(MessageRole::User, MessageContent::Text("word ".repeat(100))),
            Message::new(MessageRole::Assistant, MessageContent::Text("reply".into())),
        ];
        config.session = Some(session);
        Arc::new(crate::config::ConfigLock::new(config))
    }

    #[test]
    fn compaction_prompt_retention_uses_model_aware_threshold() {
        let params = crate::config::compaction::CompactionParams {
            keep_recent_turns: 3,
            keep_recent_tokens: 1,
            tool_output_max_chars: 2000,
        };
        let cases = [
            (Some(128), None, None),
            (Some(128), Some(200_000), None),
            (None, None, Some(0)),
            (None, Some(100), None),
            (None, Some(1_000), Some(0)),
        ];
        for (limit, configured, expected_prompt) in cases {
            let config = threshold_test_config(limit, configured);
            let (transcript, plan, _, _) =
                Config::build_compaction_transcript_preserving(&config, &params, None).unwrap();
            assert_eq!(
                plan.prompt_idx, expected_prompt,
                "limit={limit:?}, configured={configured:?}"
            );
            let rendered = transcript.fit(usize::MAX);
            let (summarized, kept) = rendered.split_once("</transcript>").unwrap();
            assert_eq!(
                summarized.contains("word word"),
                expected_prompt.is_none(),
                "{rendered}"
            );
            // A kept prompt is replayed after the summary, so the summarizer
            // is shown it as context instead of as material to summarize.
            assert_eq!(
                kept.contains("<kept_after_summary>\n<user>\nword word"),
                expected_prompt.is_some(),
                "{rendered}"
            );
        }
    }

    #[test]
    fn agent_threshold_sits_between_the_session_override_and_the_global_default() {
        let agent = |threshold: Option<&str>| {
            let front = threshold.map_or(String::new(), |t| format!("compress_threshold: {t}\n"));
            crate::config::Agent::new(
                harnx_core::agent_config::AgentConfig::from_markdown(
                    "researcher",
                    &format!("---\n{front}---\nResearch.\n"),
                )
                .unwrap(),
            )
        };
        let mut config = Config::default();
        assert_eq!(config.default_compress_threshold(), 150_000);
        config.agent = Some(agent(None));
        assert_eq!(config.default_compress_threshold(), 150_000);
        config.agent = Some(agent(Some("800000")));
        assert_eq!(config.default_compress_threshold(), 800_000);

        let mut session = crate::config::session::new(&config, "threshold", None).unwrap();
        session.model.data_mut().max_input_tokens = Some(1_000_000);
        session.tokens = 500_000;
        assert!(!session.need_compress(config.default_compress_threshold()));
        session.tokens = 800_001;
        assert!(session.need_compress(config.default_compress_threshold()));
        // A session override still wins.
        session.set_compress_threshold(Some(400_000));
        session.tokens = 500_000;
        assert!(session.need_compress(config.default_compress_threshold()));
    }

    #[derive(Default)]
    struct CollectingSink {
        events: Mutex<Vec<AgentEvent>>,
    }

    impl AgentEventSink for CollectingSink {
        fn emit(&self, event: AgentEvent) {
            self.events.lock().unwrap().push(event);
        }
    }

    #[tokio::test]
    async fn detached_compaction_completion_reaches_captured_scoped_sink() {
        let scoped = Arc::new(CollectingSink::default());

        harnx_core::sink::with_agent_event_sink(scoped.clone(), async {
            let captured = harnx_core::sink::current_agent_event_sink();
            tokio::spawn(async move {
                Config::handle_compaction_result(
                    &Ok(()),
                    std::time::Instant::now(),
                    0,
                    captured.as_ref(),
                );
            })
            .await
            .unwrap();
        })
        .await;

        let events = scoped.events.lock().unwrap();
        assert_eq!(events.len(), 1);
        assert!(matches!(
            &events[0],
            AgentEvent::Session(SessionEvent::CompactingCompleted { .. })
        ));
    }

    #[tokio::test]
    async fn detached_compaction_failure_reaches_captured_scoped_sink_with_full_error() {
        let scoped = Arc::new(CollectingSink::default());

        harnx_core::sink::with_agent_event_sink(scoped.clone(), async {
            let captured = harnx_core::sink::current_agent_event_sink();
            tokio::spawn(async move {
                let result = Err(anyhow::anyhow!("boom").context("outer"));
                Config::handle_compaction_result(
                    &result,
                    std::time::Instant::now(),
                    0,
                    captured.as_ref(),
                );
            })
            .await
            .unwrap();
        })
        .await;

        let events = scoped.events.lock().unwrap();
        assert_eq!(events.len(), 1);
        match &events[0] {
            AgentEvent::Session(SessionEvent::CompactingFailed { error, .. }) => {
                assert!(error.contains("outer"));
                assert!(error.contains("boom"));
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }

    fn image() -> harnx_core::message::MessageContentPart {
        harnx_core::message::MessageContentPart::ImageUrl {
            image_url: harnx_core::message::ImageUrl {
                url: "data:image/png;base64,AAAA".into(),
            },
        }
    }

    /// A dropped screenshot frees what the request estimate charged for it,
    /// not just its (empty) text.
    #[test]
    fn freed_tokens_counts_dropped_images() {
        use harnx_core::message::{Message, MessageContent, MessageRole};
        let mut model = harnx_core::model::Model::default();
        model.data_mut().supports_vision = true;
        let history = [
            Message::new(
                MessageRole::User,
                MessageContent::Array(vec![image(), image()]),
            ),
            Message::new(MessageRole::User, MessageContent::Text("next".into())),
        ];
        // Two images at the request estimate's 1,500 tokens each.
        assert_eq!(
            freed_tokens(&model, &history, |i| i == 1, None, None),
            3_000
        );
    }

    /// A model without vision never sends images (the request strips them),
    /// so dropping them frees nothing.
    #[test]
    fn freed_tokens_ignores_images_a_non_vision_model_never_sends() {
        use harnx_core::message::{Message, MessageContent, MessageContentPart, MessageRole};
        let model = harnx_core::model::Model::default();
        assert!(!model.supports_vision());
        let text = "word ".repeat(40);
        let history = [
            Message::new(
                MessageRole::User,
                MessageContent::Array(vec![
                    image(),
                    MessageContentPart::Text { text: text.clone() },
                    image(),
                ]),
            ),
            Message::new(MessageRole::User, MessageContent::Text("next".into())),
        ];
        assert_eq!(
            freed_tokens(&model, &history, |i| i == 1, None, None),
            harnx_core::text::estimate_context_token_length(&text)
        );
    }

    /// A dropped assistant message that wasn't the tail of the history frees
    /// only what the request estimate charged for it: its reply without the
    /// leading reasoning, even when it ends the dropped range.
    #[test]
    fn freed_tokens_keeps_each_dropped_message_tail_status() {
        use harnx_core::message::{Message, MessageContent, MessageRole};
        use harnx_core::text::estimate_context_token_length as tokens;
        let model = harnx_core::model::Model::default();
        let question = "question ".repeat(20);
        let answer = "answer ".repeat(20);
        let reasoning = "reasoning ".repeat(400);
        let history = [
            Message::new(MessageRole::User, MessageContent::Text(question.clone())),
            Message::new(
                MessageRole::Assistant,
                MessageContent::Text(format!("<think>{reasoning}</think>{answer}")),
            ),
            Message::new(MessageRole::User, MessageContent::Text("next".into())),
        ];
        assert_eq!(
            freed_tokens(&model, &history, |i| i == 2, None, None),
            tokens(&question) + tokens(&answer)
        );
    }

    /// The replacement summary is charged against everything compaction
    /// frees, so one larger than the summary it replaces (or with no summary
    /// to replace) shrinks the total instead of counting as zero.
    #[test]
    fn freed_tokens_charges_the_replacement_summary() {
        use harnx_core::message::{Message, MessageContent, MessageRole};
        use harnx_core::text::estimate_context_token_length as tokens;
        let model = harnx_core::model::Model::default();
        let history = [
            Message::new(MessageRole::User, MessageContent::Text("word ".repeat(400))),
            Message::new(MessageRole::User, MessageContent::Text("next".into())),
        ];
        let dropped_tokens = model.messages_tokens(&history[..1]);
        let freed_tokens = |new, current| freed_tokens(&model, &history, |i| i == 1, new, current);
        let pointer = "a pointer to the compact call ".repeat(10);
        let old = "old";
        assert_eq!(
            freed_tokens(Some(&pointer), Some(old)),
            dropped_tokens + tokens(old) - tokens(&pointer)
        );
        let oversized = "replacement summary ".repeat(500);
        assert!(dropped_tokens + tokens(old) < tokens(&oversized));
        assert_eq!(freed_tokens(Some(&oversized), Some(old)), 0);
        assert_eq!(
            freed_tokens(Some(&pointer), None),
            dropped_tokens - tokens(&pointer)
        );
        let large = "earlier work ".repeat(500);
        assert_eq!(
            freed_tokens(Some(&pointer), Some(&large)),
            dropped_tokens + tokens(&large) - tokens(&pointer)
        );
        // Summarize mode: the replacement isn't known, so only drops count.
        assert_eq!(freed_tokens(None, Some(&large)), dropped_tokens);
    }
}
