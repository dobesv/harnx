//! The `llm_request` span: one per provider request, carrying the request's
//! own usage, cost and outcome.

use crate::llm_call::AttemptIdentity;
use harnx_client::{Client, CompletionTokenUsage, Model, SharedProgress, StreamingUsage};
use std::time::Instant;

/// How a provider request ended, as recorded in `harnx.llm.outcome`.
pub(crate) mod outcome {
    pub(crate) const OK: &str = "ok";
    pub(crate) const ERROR: &str = "error";
    /// Aborted by the caller, or dropped before it finished.
    pub(crate) const CANCELLED: &str = "cancelled";
}

/// Usage as the provider reported it. A field it never reported stays
/// `None`, so the span never shows an unreported count as zero.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ReportedUsage {
    pub input: Option<u64>,
    pub output: Option<u64>,
    pub cache_read: Option<u64>,
    pub cache_write: Option<u64>,
}

impl ReportedUsage {
    pub(crate) fn from_streaming(usage: StreamingUsage) -> Self {
        Self {
            input: usage.input_tokens,
            output: usage.output_tokens,
            cache_read: usage.cached_tokens,
            cache_write: usage.cache_write_tokens,
        }
    }

    fn is_empty(&self) -> bool {
        [self.input, self.output, self.cache_read, self.cache_write]
            .iter()
            .all(Option::is_none)
    }

    /// Whether input or output went unreported, so a cost computed from
    /// these counts misses part of the request. Cache counts are optional:
    /// providers without prompt caching never report them.
    fn is_partial(&self) -> bool {
        self.input.is_none() || self.output.is_none()
    }

    /// The totals cost estimation works on, with unreported fields as zero.
    fn totals(&self) -> CompletionTokenUsage {
        let mut usage = CompletionTokenUsage::new(self.input, self.output, self.cache_read);
        usage.cache_write_tokens = self.cache_write.unwrap_or_default();
        usage
    }
}

/// An open `llm_request` span. Dropping it unfinished records the request as
/// cancelled, which is what happens when a caller drops the future, along
/// with any usage a watched stream had reported by then.
pub(crate) struct RequestSpan {
    span: tracing::Span,
    model: Model,
    started: Instant,
    watched: Option<SharedProgress>,
    finished: bool,
}

impl RequestSpan {
    pub(crate) fn start(client: &dyn Client, stream: bool) -> Self {
        let model = client.model();
        let span = tracing::info_span!(
            "llm_request",
            otel.kind = "client",
            gen_ai.operation.name = "chat",
            gen_ai.system = client.name(),
            gen_ai.request.model = model.name(),
            harnx.gen_ai.model.id = model.id(),
            harnx.llm.stream = stream,
            harnx.llm.call.id = tracing::field::Empty,
            harnx.llm.call.purpose = tracing::field::Empty,
            harnx.llm.attempt = tracing::field::Empty,
            harnx.session.id = tracing::field::Empty,
            harnx.agent.name = tracing::field::Empty,
            harnx.llm.outcome = tracing::field::Empty,
            harnx.llm.time_to_first_output_ms = tracing::field::Empty,
            harnx.gen_ai.usage.reported = tracing::field::Empty,
            gen_ai.usage.input_tokens = tracing::field::Empty,
            gen_ai.usage.output_tokens = tracing::field::Empty,
            gen_ai.usage.cache_read.input_tokens = tracing::field::Empty,
            gen_ai.usage.cache_write.input_tokens = tracing::field::Empty,
            harnx.gen_ai.usage.cached_tokens = tracing::field::Empty,
            harnx.gen_ai.cost.status = tracing::field::Empty,
            harnx.gen_ai.cost.usd = tracing::field::Empty,
            otel.status_code = tracing::field::Empty,
            otel.status_description = tracing::field::Empty,
        );
        if let Some(identity) = AttemptIdentity::next() {
            identity.record(&span);
        }
        Self {
            span,
            model: model.clone(),
            started: Instant::now(),
            watched: None,
            finished: false,
        }
    }

    /// Follow a stream's progress, so the request records its first output
    /// and the usage reported mid-stream even if its future is dropped.
    pub(crate) fn watch(&mut self, progress: SharedProgress) {
        self.watched = Some(progress);
    }

    pub(crate) fn span(&self) -> &tracing::Span {
        &self.span
    }

    /// Record how long the watched stream's first output took to arrive.
    fn record_first_output(&self) {
        let first = self.watched.as_ref().and_then(|p| p.get().first_output_at);
        if let Some(at) = first {
            let elapsed = at.saturating_duration_since(self.started);
            self.span.record(
                "harnx.llm.time_to_first_output_ms",
                i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX),
            );
        }
    }

    /// Close the request with its outcome and whatever usage the provider
    /// reported, even for a failed or cancelled request: a provider may bill
    /// for work it did before the failure.
    pub(crate) fn finish(
        mut self,
        outcome: &'static str,
        usage: ReportedUsage,
        error: Option<&anyhow::Error>,
    ) {
        self.finished = true;
        self.record_first_output();
        let span = &self.span;
        span.record("harnx.llm.outcome", outcome);
        if let Some(error) = error {
            span.record("otel.status_code", "ERROR");
            // Display only: the outer context is safe to export, while the
            // cause chain can carry a provider's response body.
            span.record("otel.status_description", error.to_string());
        }
        record_usage(span, &self.model, usage);
    }
}

impl Drop for RequestSpan {
    fn drop(&mut self) {
        if !self.finished {
            self.span.record("harnx.llm.outcome", outcome::CANCELLED);
            self.record_first_output();
            let usage = self
                .watched
                .as_ref()
                .map(|progress| ReportedUsage::from_streaming(progress.get().usage))
                .unwrap_or_default();
            record_usage(&self.span, &self.model, usage);
        }
    }
}

fn record_usage(span: &tracing::Span, model: &Model, usage: ReportedUsage) {
    if usage.is_empty() {
        span.record("harnx.gen_ai.usage.reported", false);
        span.record("harnx.gen_ai.cost.status", "no_usage");
        return;
    }
    span.record("harnx.gen_ai.usage.reported", true);
    for (field, tokens) in [
        ("gen_ai.usage.input_tokens", usage.input),
        ("gen_ai.usage.output_tokens", usage.output),
        ("gen_ai.usage.cache_read.input_tokens", usage.cache_read),
        ("gen_ai.usage.cache_write.input_tokens", usage.cache_write),
        ("harnx.gen_ai.usage.cached_tokens", usage.cache_read),
    ] {
        if let Some(tokens) = tokens {
            span.record(field, i64::try_from(tokens).unwrap_or(i64::MAX));
        }
    }
    // `cost_usd` refuses a partial price rather than under-report, so a
    // missing price is recorded as such instead of as a zero cost. Partial
    // usage still gets a cost built from what was reported, marked partial.
    match model.cost_usd(&usage.totals()) {
        Some(cost) => {
            let status = if usage.is_partial() {
                "partial"
            } else {
                "priced"
            };
            span.record("harnx.gen_ai.cost.status", status);
            span.record("harnx.gen_ai.cost.usd", cost);
        }
        None => {
            span.record("harnx.gen_ai.cost.status", "unpriced");
        }
    }
}

#[cfg(test)]
#[path = "request_span_tests.rs"]
mod tests;
