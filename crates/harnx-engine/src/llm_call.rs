//! Identity shared by the provider requests that make up one logical model
//! call, for tracing.
//!
//! A logical call is one request for a completion, such as a turn's next
//! reply, a title, or a compaction summary. Retries, the repeat-note retry and
//! fallback models each send another provider request for the same call. The
//! runtime opens an [`LlmCallScope`] around the whole call; every
//! `llm_request` span created inside it carries the call id, its purpose, the
//! session and agent, and its 1-based attempt number. That lets a trace
//! backend count each provider request once and still group them by call,
//! session or agent without joining spans.
//!
//! The scope is a Tokio task-local, so it doesn't follow a request into a
//! task spawned with `tokio::spawn`: a request sent from there gets an
//! `llm_request` span with no call identity or attempt number.
//!
//! Counters are recorded as `i64`. `tracing-opentelemetry` exports `u32` and
//! `u64` span fields as string attributes, which trace backends can't sum.

use harnx_core::agent_config::{ExperimentArm, ExperimentTelemetry};
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use tracing::Instrument;

/// Why a logical model call was made, recorded as `harnx.llm.call.purpose`.
/// The names are fixed so a trace backend can group by them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LlmCallPurpose(pub &'static str);

impl LlmCallPurpose {
    /// The next reply in an agent turn.
    pub const TURN: Self = Self("turn");
    /// A session title.
    pub const TITLE: Self = Self("title");
    /// A compaction summary.
    pub const COMPACTION: Self = Self("compaction");
}

tokio::task_local! {
    static PURPOSE: LlmCallPurpose;
    static CURRENT_CALL: Arc<LlmCallScope>;
}

/// Run `future` with every logical call it opens marked as `purpose`.
///
/// Callers set the purpose where they know it, and the retry wrapper that
/// opens the scope reads it with [`current_purpose`], so the purpose doesn't
/// have to be threaded through every call signature.
pub async fn with_purpose<F: Future>(purpose: LlmCallPurpose, future: F) -> F::Output {
    PURPOSE.scope(purpose, future).await
}

/// The purpose set by the nearest [`with_purpose`], or [`LlmCallPurpose::TURN`].
///
/// The default only labels spans; trace input policy is set independently
/// through `chat_content::TraceInput`.
pub fn current_purpose() -> LlmCallPurpose {
    PURPOSE
        .try_with(|purpose| *purpose)
        .unwrap_or(LlmCallPurpose::TURN)
}

/// One logical model call: its identity and the number of provider requests
/// sent for it so far.
#[derive(Debug)]
pub struct LlmCallScope {
    call_id: String,
    purpose: LlmCallPurpose,
    session_id: Option<String>,
    agent_name: Option<String>,
    experiment: Option<ExperimentTelemetry>,
    attempts: AtomicU32,
    finished: AtomicBool,
    span: tracing::Span,
}

impl LlmCallScope {
    pub fn new(
        purpose: LlmCallPurpose,
        session_id: Option<String>,
        agent_name: Option<String>,
    ) -> Arc<Self> {
        Self::new_with_experiment(purpose, session_id, agent_name, None)
    }

    /// Open a logical call with the active session's assignment, independently
    /// of the helper agent/model used for accounting.
    pub fn new_with_experiment(
        purpose: LlmCallPurpose,
        session_id: Option<String>,
        agent_name: Option<String>,
        experiment: Option<ExperimentTelemetry>,
    ) -> Arc<Self> {
        let call_id = uuid::Uuid::new_v4().to_string();
        let span = tracing::info_span!(
            "llm_call",
            otel.kind = "internal",
            harnx.llm.call.id = call_id.as_str(),
            harnx.llm.call.purpose = purpose.0,
            harnx.session.id = session_id.as_deref(),
            harnx.agent.name = agent_name.as_deref(),
            harnx.experiment.label = tracing::field::Empty,
            harnx.experiment.arm = tracing::field::Empty,
            harnx.experiment.applied = tracing::field::Empty,
            harnx.llm.call.attempts = tracing::field::Empty,
            harnx.llm.outcome = tracing::field::Empty,
            harnx.gen_ai.model.id = tracing::field::Empty,
            otel.status_code = tracing::field::Empty,
            otel.status_description = tracing::field::Empty,
        );
        record_experiment(&span, experiment.as_ref());
        Arc::new(Self {
            call_id,
            purpose,
            session_id,
            agent_name,
            experiment,
            attempts: AtomicU32::new(0),
            finished: AtomicBool::new(false),
            span,
        })
    }

    pub fn call_id(&self) -> &str {
        &self.call_id
    }

    /// How many provider requests have been sent for this call.
    pub fn attempts(&self) -> u32 {
        self.attempts.load(Ordering::Relaxed)
    }

    /// Run `future` inside this call: its provider requests become children
    /// of the `llm_call` span and are numbered from 1.
    pub async fn run<F: Future>(self: &Arc<Self>, future: F) -> F::Output {
        let span = self.span.clone();
        CURRENT_CALL
            .scope(self.clone(), future.instrument(span))
            .await
    }

    /// Record how the call ended. `model_id` is the model that produced the
    /// reply, which differs from the requested one after a fallback. An
    /// aborted call counts as cancelled even when it returned the partial
    /// reply it had.
    pub fn finish(&self, model_id: Option<&str>, error: Option<&anyhow::Error>, aborted: bool) {
        self.finished.store(true, Ordering::Relaxed);
        self.span
            .record("harnx.llm.call.attempts", i64::from(self.attempts()));
        if let Some(model_id) = model_id {
            self.span.record("harnx.gen_ai.model.id", model_id);
        }
        match error {
            _ if aborted => {
                self.span.record("harnx.llm.outcome", "cancelled");
            }
            None => {
                self.span.record("harnx.llm.outcome", "ok");
            }
            Some(error) => {
                self.span.record("harnx.llm.outcome", "error");
                self.span.record("otel.status_code", "ERROR");
                // Display only: the outer context is safe to export, while
                // the cause chain can carry a provider's response body.
                self.span
                    .record("otel.status_description", error.to_string());
                log::warn!(
                    "LLM call failed: call_id={} purpose={} session_id={} attempts={} error={error}",
                    self.call_id,
                    self.purpose.0,
                    self.session_id.as_deref().unwrap_or_default(),
                    self.attempts(),
                );
            }
        }
    }
}

impl Drop for LlmCallScope {
    /// A call whose future was dropped before [`finish`](Self::finish)
    /// still says how far it got.
    fn drop(&mut self) {
        if !*self.finished.get_mut() {
            self.span
                .record("harnx.llm.call.attempts", i64::from(self.attempts()));
            self.span.record("harnx.llm.outcome", "cancelled");
        }
    }
}

/// Record assignment on a span that declares all three experiment fields.
/// Unenrolled sessions omit the fields instead of exporting an empty cohort.
pub fn record_experiment(span: &tracing::Span, experiment: Option<&ExperimentTelemetry>) {
    if let Some(experiment) = experiment {
        span.record("harnx.experiment.label", experiment.label.as_str());
        span.record(
            "harnx.experiment.arm",
            match experiment.arm {
                ExperimentArm::Baseline => "baseline",
                ExperimentArm::Variant => "variant",
            },
        );
        span.record("harnx.experiment.applied", experiment.applied);
    }
}

/// The identity a provider request records on its `llm_request` span.
pub(crate) struct AttemptIdentity {
    pub call: Arc<LlmCallScope>,
    pub attempt: u32,
}

impl AttemptIdentity {
    /// Claim the next attempt number of the current call, if there is one.
    pub(crate) fn next() -> Option<Self> {
        CURRENT_CALL
            .try_with(|call| {
                let attempt = call.attempts.fetch_add(1, Ordering::Relaxed) + 1;
                Self {
                    call: call.clone(),
                    attempt,
                }
            })
            .ok()
    }

    pub(crate) fn record(&self, span: &tracing::Span) {
        record_experiment(span, self.call.experiment.as_ref());
        span.record("harnx.llm.call.id", self.call.call_id.as_str());
        span.record("harnx.llm.call.purpose", self.call.purpose.0);
        span.record("harnx.llm.attempt", i64::from(self.attempt));
        if let Some(session_id) = &self.call.session_id {
            span.record("harnx.session.id", session_id.as_str());
        }
        if let Some(agent_name) = &self.call.agent_name {
            span.record("harnx.agent.name", agent_name.as_str());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn purpose_defaults_to_turn_and_nests() {
        assert_eq!(current_purpose(), LlmCallPurpose::TURN);
        let inner = with_purpose(LlmCallPurpose::TITLE, async {
            let title = current_purpose();
            let nested =
                with_purpose(LlmCallPurpose::COMPACTION, async { current_purpose() }).await;
            (title, nested, current_purpose())
        })
        .await;
        assert_eq!(
            inner,
            (
                LlmCallPurpose::TITLE,
                LlmCallPurpose::COMPACTION,
                LlmCallPurpose::TITLE
            )
        );
    }

    #[test]
    fn only_a_failed_call_is_logged() {
        harnx_core::require_nextest();
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("harnx.log");
        harnx_core::logging::init_with(harnx_core::logging::LogSettings {
            level: log::LevelFilter::Warn,
            format: harnx_core::logging::LogFormat::Text,
            filter: "harnx".to_string(),
            exclude_targets: Vec::new(),
            dest: harnx_core::logging::LogDest::File(path.clone()),
            max_bytes: None,
        })
        .expect("logger");
        let error = anyhow::anyhow!("provider unavailable");
        let call = || LlmCallScope::new(LlmCallPurpose::TURN, None, None);
        let failed = call();
        failed.finish(None, Some(&error), false);
        call().finish(None, Some(&error), true);
        call().finish(None, None, false);

        let log = std::fs::read_to_string(path).expect("log file");
        assert_eq!(log.lines().count(), 1, "{log}");
        assert!(log.contains(failed.call_id()), "{log}");
        assert!(log.contains("provider unavailable"), "{log}");
    }

    #[tokio::test]
    async fn attempts_are_numbered_within_their_call_only() {
        assert!(AttemptIdentity::next().is_none());
        let call = LlmCallScope::new(LlmCallPurpose::TURN, None, None);
        let numbers = call
            .run(async {
                let first = AttemptIdentity::next().map(|a| a.attempt);
                let second = AttemptIdentity::next().map(|a| a.attempt);
                (first, second)
            })
            .await;
        assert_eq!(numbers, (Some(1), Some(2)));
        assert_eq!(call.attempts(), 2);

        let other = LlmCallScope::new(LlmCallPurpose::TURN, None, None);
        let first = other.run(async { AttemptIdentity::next().map(|a| a.attempt) });
        assert_eq!(first.await, Some(1));
        assert_ne!(call.call_id(), other.call_id());
    }
}
