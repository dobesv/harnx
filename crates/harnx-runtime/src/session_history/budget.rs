//! How many bytes one history read may return.
//!
//! The history tool's budget starts from the caller's `max_output_bytes`, or
//! 32 KiB when it is left out, and is then held to a share of the room left
//! before the session's next compaction. A read that would otherwise fill the
//! context with an earlier result is what pushes a session into compacting
//! again right after it compacted. Every read path measures its final
//! provider response, the JSON text block plus `structuredContent` in script
//! mode, against the budget resolved here.

use harnx_core::session::Session;
use serde_json::{json, Value};

/// Default `max_output_bytes` of the history tool. `session_load` keeps the
/// shared reader default (128 KiB); this tool's reads land in the reading
/// agent's own context, where a smaller default leaves room for the work.
pub(crate) const HISTORY_DEFAULT_MAX_OUTPUT_BYTES: usize = 32_768;
/// The headroom clamp never goes below this, so a read near or past the
/// compaction threshold still returns something usable.
pub(crate) const HEADROOM_FLOOR_BYTES: usize = 4_096;
/// Share of the room left before compaction that one read may use. The rest
/// covers the lag in the token estimate (it trails the latest model
/// response and leaves out the system prompt and tool definitions) and a few
/// more tool calls.
pub(crate) const HEADROOM_SHARE_PERCENT: usize = 25;
/// Denominator of [`HEADROOM_SHARE_PERCENT`].
const PERCENT: usize = 100;

/// The session's room before compaction, as the provider can see it while a
/// tool call runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ContextHeadroom {
    /// Effective compaction threshold. Zero means compaction is disabled.
    pub(crate) threshold_tokens: usize,
    /// Approximate tokens the session's context holds now.
    pub(crate) used_tokens: usize,
}

impl ContextHeadroom {
    /// Read the threshold and current usage off the active session.
    ///
    /// Usage is the same baseline compaction uses (`Session::update_tokens`):
    /// the provider-counted `context_tokens` when it was captured under the
    /// session's configured model (even if a fallback model answered), plus
    /// the estimated growth of the messages since. Otherwise (no count yet,
    /// or the model was switched since) it is the estimate over the session's
    /// messages alone, which leaves out the system prompt and tool
    /// definitions; the 25% share absorbs that.
    ///
    /// The threshold is the answering model's, as preflight applies it: after
    /// a fallback that model gets the next request.
    pub(crate) fn of_session(session: &Session, default_threshold: usize) -> Self {
        let model = session.model();
        let threshold_tokens = harnx_core::session::effective_compress_threshold(
            session.answering_model(),
            session.compress_threshold,
            default_threshold,
        );
        // Counting serializes every live message; a disabled threshold never
        // clamps, so skip it.
        if threshold_tokens == 0 {
            return Self {
                threshold_tokens,
                used_tokens: 0,
            };
        }
        let estimate = model.total_tokens(&session.messages);
        let used_tokens = session
            .context_tokens
            .as_ref()
            .filter(|count| count.session_model == model.id())
            .map_or(estimate, |count| count.with_message_delta(estimate));
        Self {
            threshold_tokens,
            used_tokens,
        }
    }

    /// Bytes one read may use, or `None` when compaction is disabled.
    fn clamp_bytes(&self) -> Option<usize> {
        if self.threshold_tokens == 0 {
            return None;
        }
        let headroom_tokens = self.threshold_tokens.saturating_sub(self.used_tokens);
        let headroom_bytes = harnx_core::text::context_tokens_to_bytes(headroom_tokens);
        let share = headroom_bytes.saturating_mul(HEADROOM_SHARE_PERCENT) / PERCENT;
        Some(share.max(HEADROOM_FLOOR_BYTES))
    }
}

/// The byte budget of one history read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HistoryBudget {
    /// `max_output_bytes` as the caller passed it. Continuations repeat this,
    /// never the clamped value, so a later read gets its own clamp.
    pub(crate) supplied: Option<usize>,
    /// What the caller asked for, or the tool's default.
    pub(crate) requested: usize,
    /// What the final response must fit: `requested`, or less when the
    /// headroom clamp is lower.
    pub(crate) applied: usize,
}

impl HistoryBudget {
    /// Resolve the effective budget of one history read:
    /// `min(requested or 32 KiB, max(4 KiB, 25% of the headroom in bytes))`.
    /// No headroom (no session) or a disabled threshold means no clamp.
    /// `supplied` must already be validated against the reader's 1 KiB to
    /// 300 KiB range.
    pub(crate) fn resolve(supplied: Option<usize>, headroom: Option<ContextHeadroom>) -> Self {
        let requested = supplied.unwrap_or(HISTORY_DEFAULT_MAX_OUTPUT_BYTES);
        let applied = headroom
            .and_then(|headroom| headroom.clamp_bytes())
            .map_or(requested, |clamp| requested.min(clamp));
        Self {
            supplied,
            requested,
            applied,
        }
    }

    /// Whether the headroom clamp could lower this budget at all. It never
    /// goes below [`HEADROOM_FLOOR_BYTES`], so a request at or under the
    /// floor can skip measuring the session.
    pub(crate) fn clamp_can_lower(&self) -> bool {
        self.requested > HEADROOM_FLOOR_BYTES
    }

    /// The headroom clamp lowered the budget.
    pub(crate) fn clamped(&self) -> bool {
        self.applied < self.requested
    }

    /// The `budget` field a response carries when the clamp lowered its
    /// budget, and nothing otherwise.
    pub(crate) fn report(&self) -> Option<Value> {
        self.clamped().then(|| {
            json!({
                "requested": self.requested,
                "applied": self.applied,
                "reason": "context_headroom",
            })
        })
    }

    /// Add the `budget` field to an object response when there is one.
    pub(crate) fn annotate(&self, mut value: Value) -> Value {
        if let (Some(report), Some(fields)) = (self.report(), value.as_object_mut()) {
            fields.insert("budget".to_string(), report);
        }
        value
    }

    /// Whether `value`, returned as this tool's JSON response, fits.
    pub(crate) fn fits(&self, value: &Value, structured: bool) -> bool {
        response_len(value, structured) <= self.applied
    }

    /// Whether an already built provider response (the body view's plain
    /// text and `structuredContent`) fits.
    pub(crate) fn fits_output(&self, output: &Value) -> bool {
        output_len(output) <= self.applied
    }

    /// The error for a read whose smallest useful response doesn't fit.
    /// When the clamp set the limit, raising `max_output_bytes` wouldn't
    /// help, so the message says how to narrow this kind of read instead.
    pub(crate) fn too_small(&self, what: &str, kind: ReadKind) -> String {
        if self.clamped() {
            format!(
                "{what} does not fit the {} bytes this read is limited to: the session is close \
                 to its compaction threshold, so reads are held to a share of the room left \
                 (requested {} bytes). Narrow the read instead of raising max_output_bytes: {}",
                self.applied,
                self.requested,
                kind.narrowing()
            )
        } else {
            format!(
                "{what} does not fit max_output_bytes {}; retry with a larger max_output_bytes \
                 or narrow the read",
                self.applied
            )
        }
    }
}

/// Which arguments a read accepts, so a budget error only suggests ones that
/// work. The body view words its own error (`body::too_small`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReadKind {
    /// Ordinary entry reads: filters, index ranges, `call_id`, previews.
    Entries,
    /// Navigation: chronological `view: "outline"` reads, which reject `jaq`
    /// and `head_lines`/`tail_lines` but keep filters and index ranges, and
    /// `select`/`content_pointer` reads, which also reject filters and index
    /// ranges. Its advice offers options for one kind or the other (a lower
    /// `limit`, or `max_depth`, a section or a narrower `content_pointer`)
    /// and never the filters or previews a selection would reject.
    Navigation,
}

impl ReadKind {
    fn narrowing(self) -> &'static str {
        match self {
            Self::Entries => {
                "pass call_id, filter with types/tool_name/text_regex, lower limit or \
                 head_lines/tail_lines, use view=outline, or search one tool result with \
                 view: \"body\", call_id and grep"
            }
            Self::Navigation => {
                "lower limit or max_depth, read one section or a narrower content_pointer, or \
                 search a tool result with view: \"body\", call_id and grep"
            }
        }
    }
}

/// Size of `value` as the tool returns it: the JSON text block, plus the
/// same value again as `structuredContent` when a script called the tool.
pub(crate) fn response_len(value: &Value, structured: bool) -> usize {
    output_len(&crate::tool::session_json_output(value.clone(), structured).value)
}

/// Size of a provider response value as returned: its serialized JSON,
/// envelope and escaping included. Every history read path measures this.
pub(crate) fn output_len(output: &Value) -> usize {
    output.to_string().len()
}

#[cfg(test)]
mod tests;
