//! Retain a complete source while presenting a caller-selected, derived excerpt.

use harnx_core::cid_url::SessionRef;
use serde_json::{Map, Value};

use super::{
    aggregate::with_text,
    presentation::{recovery_hint, text_mime, FitJob},
    serialized_len, ResultLimits,
};
use crate::output_policy::ResultShape;

/// Source and display are separate: the excerpt may have been selected,
/// sanitized or otherwise transformed since the original was produced.
pub struct TextExcerpt<'a> {
    pub original: &'a str,
    pub text: &'a str,
    /// Required disclosure when selection omitted source content. No byte-cap
    /// claim: selection need not overflow the operator's result policy.
    pub selection: Option<&'a str>,
    /// Optional original-coordinate continuation, valid only if the entire
    /// excerpt is delivered. Never included after further fitting or in raw mode.
    pub continuation: Option<&'a str>,
}

impl ResultLimits {
    /// Bound a selected presentation and retain the complete transformed source.
    /// Call only for omitted content or actual overflow; fitting uncut results
    /// should pass through without storage access. Existing whole-source callers
    /// should continue to use `preview_tool_text`.
    pub async fn preview_tool_excerpt(
        &self,
        tool: &str,
        excerpt: TextExcerpt<'_>,
        mime: Option<&str>,
        session: Option<&SessionRef>,
    ) -> Value {
        if excerpt.selection.is_none() && excerpt.original == excerpt.text {
            return self
                .preview_tool_text(tool, excerpt.original, mime, session)
                .await;
        }
        let policy = self.policies.for_tool(tool);
        let mime = text_mime(policy.shape, mime, excerpt.original);
        let retention = self.retention(policy, session).await;
        let url = match retention {
            Some(retention) => retention.store(&mime, excerpt.original.as_bytes()).await,
            None => None,
        };
        let recovery = original_recovery(url.as_ref(), &mime);
        let selection = excerpt.selection.unwrap_or_default();
        let notice = format!("[{selection}{recovery}]");
        let envelope = Map::from_iter([("isError".to_owned(), Value::Bool(false))]);
        if serialized_len(&with_text(&envelope, notice.clone())) > policy.max_bytes {
            return excerpt_minimal(
                excerpt.selection.is_some(),
                excerpt.selection.is_none(),
                url.is_some(),
            );
        }
        // Measure the selected presentation plus all required notices, even
        // for raw mode, which ultimately displays only the notice.
        let selected = format!("{notice}\n{}", excerpt.text);
        let selected_size = serialized_len(&with_text(&envelope, selected.clone()));
        let overflow = selected_size > policy.max_bytes;
        if !overflow {
            return fitting_excerpt(
                &envelope,
                policy,
                &notice,
                selected,
                url.is_none().then_some(excerpt.continuation).flatten(),
            );
        }
        let notice = format!(
            "[{selection}Selected presentation exceeded the {}-byte result limit ({selected_size} bytes serialized). {recovery}]",
            policy.max_bytes,
        );
        let wrap_envelope = envelope.clone();
        let job = FitJob {
            source: excerpt.text.into(),
            mime,
            policy,
            url: url.as_ref().map(ToString::to_string),
            notice,
            budget: policy.max_bytes,
            wrap: Box::new(move |text| with_text(&wrap_envelope, text)),
        };
        match job.run_derived().await {
            Some(result) => result,
            None => excerpt_minimal(excerpt.selection.is_some(), overflow, url.is_some()),
        }
    }
}

fn fitting_excerpt(
    envelope: &Map<String, Value>,
    policy: crate::output_policy::OutputPolicy,
    notice: &str,
    selected: String,
    continuation: Option<&str>,
) -> Value {
    let result = match policy.shape {
        ResultShape::Raw => notice.to_owned(),
        _ => selected,
    };
    if policy.shape != ResultShape::Raw {
        if let Some(hint) = continuation {
            let candidate = with_text(envelope, format!("{result}\n{hint}"));
            if serialized_len(&candidate) <= policy.max_bytes {
                return candidate;
            }
        }
    }
    // Continuation is optional; dropping it preserves the whole excerpt.
    with_text(envelope, result)
}

/// Fixed-size fallback, without optional metadata or a promise of a link.
fn excerpt_minimal(selected: bool, overflow: bool, retained: bool) -> Value {
    let reason = match (selected, overflow) {
        (true, false) => "Selection omitted source content.",
        (true, true) => {
            "Selection omitted source content; selected presentation exceeded the result limit."
        }
        _ => "Selected presentation exceeded the result limit.",
    };
    let retention = match retained {
        true => "Original retained in session attachments; reference does not fit.",
        false => "Original not retained.",
    };
    with_text(
        &Map::from_iter([("isError".to_owned(), Value::Bool(false))]),
        format!("{reason} {retention}"),
    )
}

fn original_recovery(url: Option<&harnx_core::cid_url::CidUrl>, mime: &str) -> String {
    match url {
        Some(url) => format!(
            "Full original: {url}. {}",
            recovery_hint(&url.to_string(), mime)
        ),
        None => "original not retained.".to_owned(),
    }
}
