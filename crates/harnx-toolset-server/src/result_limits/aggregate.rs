//! Whole-result summary for results whose parts can't be bounded one by one:
//! many fitting parts, oversized `structuredContent` or metadata, or
//! malformed content. The reply is text content only, so no partial payload is
//! presented as structured data; `isError` keeps the upstream value.
//!
//! Previews and the retained copy are built from the result without its
//! user-only content blocks: both reach the model, and a tool's user-only
//! blocks (A2UI surfaces included) must not.

use harnx_core::tool_audience::without_user_only_blocks;
use serde_json::{json, Map, Value};

use super::{
    presentation::{recovery_hint, FitJob},
    serialized_len, Normalization,
};
use crate::output_policy::OutputPolicy;

const JSON: &str = "application/json";
/// Kept `_meta` may use at most this share of the cap.
const META_SHARE: usize = 4;
const USER_ONLY_OMITTED: &str =
    "\n[Content addressed only to the user was left out of this preview and the retained copy.]";

impl Normalization<'_> {
    pub(super) async fn aggregate(&self) -> Value {
        let visible = without_user_only_blocks(self.original);
        let omitted_user_only = matches!(visible, std::borrow::Cow::Owned(_));
        // Display for Value is its compact serialization.
        let serialized = visible.to_string();
        let bytes = serialized.as_bytes();
        let url = match self.retention {
            Some(retention) => retention.store(JSON, bytes).await,
            None => None,
        };
        let envelope = envelope(self.original, self.policy.max_bytes);
        let url_text = url.as_ref().map(ToString::to_string);
        let mut notice = notice(self, &envelope, url_text.as_deref());
        if omitted_user_only {
            notice.push_str(USER_ONLY_OMITTED);
        }
        let wrap_envelope = envelope.clone();
        let job = FitJob {
            source: serialized.as_str().into(),
            mime: JSON.to_owned(),
            policy: self.policy,
            url: url.as_ref().map(ToString::to_string),
            notice,
            budget: self.policy.max_bytes,
            wrap: Box::new(move |text| with_text(&wrap_envelope, text)),
        };
        match job.run().await {
            Some(result) => result,
            None => minimal(&envelope, url.is_some()),
        }
    }
}

/// `isError` and a small enough `_meta` from the original.
fn envelope(original: &Value, max_bytes: usize) -> Map<String, Value> {
    let mut envelope = Map::new();
    envelope.insert(
        "isError".into(),
        Value::Bool(original["isError"].as_bool().unwrap_or(false)),
    );
    if let Some(meta) = original.get("_meta") {
        if serialized_len(meta) <= max_bytes / META_SHARE {
            envelope.insert("_meta".into(), meta.clone());
        }
    }
    envelope
}

pub(super) fn with_text(envelope: &Map<String, Value>, text: String) -> Value {
    let mut result = envelope.clone();
    result.insert("content".into(), json!([{"type": "text", "text": text}]));
    Value::Object(result)
}

fn notice(
    normalization: &Normalization<'_>,
    envelope: &Map<String, Value>,
    url: Option<&str>,
) -> String {
    let OutputPolicy { max_bytes, .. } = normalization.policy;
    let size = normalization.size;
    let replaced = replaced_fields(normalization.original, envelope);
    let exceeded = format!("[Result exceeded the {max_bytes}-byte result limit ({size} bytes serialized); {replaced} replaced by this text");
    match url {
        Some(url) => {
            let hint = recovery_hint(url, JSON);
            format!("{exceeded}. Full original result ({JSON}): {url}. {hint}]")
        }
        None => format!("{exceeded}; original not retained.]"),
    }
}

/// Names of the original's fields this summary stands in for: all but those
/// the envelope kept (`_meta` only when it was small enough).
fn replaced_fields(original: &Value, envelope: &Map<String, Value>) -> String {
    let names: Vec<&str> = original
        .as_object()
        .map(|fields| {
            fields
                .keys()
                .map(String::as_str)
                .filter(|name| !envelope.contains_key(*name))
                .collect()
        })
        .unwrap_or_default();
    match names.as_slice() {
        [] => "the result was".to_owned(),
        [one] => format!("{one} was"),
        many => format!("{} were", many.join(", ")),
    }
}

/// Last resort when not even the notice fits the cap.
pub(super) fn minimal(envelope: &Map<String, Value>, retained: bool) -> Value {
    let text = match retained {
        true => "Result exceeded the result limit; original retained in session attachments; reference does not fit.",
        false => "Result exceeded the result limit; original not retained.",
    };
    let mut result = with_text(envelope, text.to_owned());
    result.as_object_mut().map(|fields| fields.remove("_meta"));
    result
}
