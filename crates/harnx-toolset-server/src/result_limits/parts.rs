//! Per-part replacements preserve bytes, MIME and representable part fields.

use base64::{engine::general_purpose::STANDARD, Engine};
use harnx_core::cid_url::CidUrl;
use harnx_core::text_mime::is_text_mime_type;
use harnx_core::tool_audience::is_user_only_block;
use serde_json::{json, Value};

use super::{
    presentation::{raw_mime, recovery_hint, result_limit_notice, text_mime, FitJob},
    serialized_len, Normalization,
};
use crate::output_policy::ResultShape;

const OCTET_STREAM: &str = "application/octet-stream";

#[derive(Clone)]
struct ContentPart {
    original: Value,
    kind: PartKind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PartKind {
    Text,
    Media,
    Resource,
}

impl ContentPart {
    fn parse(original: &Value) -> Option<Self> {
        let kind = match original["type"].as_str()? {
            "text" => PartKind::Text,
            "image" | "audio" => PartKind::Media,
            "resource" => PartKind::Resource,
            _ => return None,
        };
        Some(Self {
            original: original.clone(),
            kind,
        })
    }

    fn payload(&self) -> &Value {
        match self.kind {
            PartKind::Resource => &self.original["resource"],
            _ => &self.original,
        }
    }

    fn text(&self) -> Option<&str> {
        match self.kind {
            PartKind::Media => None,
            _ => self.payload().get("text").and_then(Value::as_str),
        }
    }

    fn declared_mime(&self) -> Option<&str> {
        self.payload().get("mimeType").and_then(Value::as_str)
    }

    fn with_text(&self, text: String) -> Value {
        let mut replacement = self.original.clone();
        let target = match self.kind {
            PartKind::Resource => &mut replacement["resource"],
            _ => &mut replacement,
        };
        target["text"] = Value::String(text);
        replacement
    }

    /// Decoded binary payload, or `None` when it must stay recoverable as
    /// full JSON instead (malformed base64, nested and outer `_meta`).
    fn binary(&self) -> Option<(&str, Vec<u8>)> {
        let field = match self.kind {
            // A resource_link cannot represent both nested and outer _meta.
            PartKind::Resource if self.payload().get("_meta").is_some() => return None,
            PartKind::Resource => "blob",
            _ => "data",
        };
        let encoded = self.payload().get(field)?.as_str()?;
        let bytes = STANDARD.decode(encoded).ok()?;
        Some((encoded, bytes))
    }

    fn link(&self, url: &CidUrl, mime: &str, bytes: &[u8]) -> Value {
        let name = match self.kind {
            PartKind::Resource => "resource",
            _ => self.original["type"].as_str().unwrap_or("media"),
        };
        let mut replacement = json!({"type": "resource_link", "uri": url.to_string(), "name": format!("{name} attachment"), "mimeType": mime, "size": bytes.len()});
        if let Some(uri) = self.payload().get("uri").and_then(Value::as_str) {
            let hint = recovery_hint(&url.to_string(), readable_as(mime, bytes));
            replacement["description"] = Value::String(format!("Original resource: {uri}. {hint}"));
        }
        for field in ["annotations", "_meta"] {
            if let Some(value) = self.original.get(field) {
                replacement[field] = value.clone();
            }
        }
        replacement
    }
}

/// The MIME type that says how `attachment_read` can show `bytes`. The
/// declared type may claim text the bytes don't hold, and a text read of
/// those fails.
fn readable_as<'a>(declared: &'a str, bytes: &[u8]) -> &'a str {
    if is_text_mime_type(declared) && std::str::from_utf8(bytes).is_err() {
        return OCTET_STREAM;
    }
    declared
}

/// Whether [`replace_part`] will replace `original` within `budget`. It
/// won't for a user-only part, an unknown part type, binary data with no
/// retention or no decodable payload, or a notice or link over `budget`;
/// those need the aggregate summary. Checked for every part before any
/// upload, so a fallback never orphans an earlier part's retained copy.
pub(super) fn may_replace(
    original: &Value,
    budget: usize,
    normalization: &Normalization<'_>,
) -> bool {
    // A user-only part's preview or retained copy would reach the model.
    if is_user_only_block(original) {
        return false;
    }
    let Some(part) = ContentPart::parse(original) else {
        return false;
    };
    match part.text() {
        Some(_) => TextPlan::new(&part, normalization).fits(&part, budget),
        None => BinaryPlan::new(&part, normalization)
            .is_some_and(|plan| serialized_len(&plan.link(&part)) <= budget),
    }
}

/// Text part MIME and its notice, linked to a retained copy when retention
/// is configured. Computed without uploading.
struct TextPlan {
    mime: String,
    url: Option<CidUrl>,
    notice: String,
}

impl TextPlan {
    fn new(part: &ContentPart, normalization: &Normalization<'_>) -> Self {
        let text = part.text().unwrap_or_default();
        let policy = normalization.policy;
        let mime = text_mime(policy.shape, part.declared_mime(), text);
        let url = normalization
            .retention
            .map(|retention| retention.url(&mime, text.as_bytes()));
        let notice = exceeded_notice(
            "Result part",
            policy.max_bytes,
            text.len(),
            &mime,
            url.as_ref(),
        );
        Self { mime, url, notice }
    }

    fn fits(&self, part: &ContentPart, budget: usize) -> bool {
        serialized_len(&part.with_text(self.notice.clone())) <= budget
    }
}

/// Binary part MIME, size and retained URL. Computed without uploading.
struct BinaryPlan {
    mime: String,
    url: CidUrl,
    bytes: Vec<u8>,
}

impl BinaryPlan {
    fn new(part: &ContentPart, normalization: &Normalization<'_>) -> Option<Self> {
        let retention = normalization.retention?;
        let (encoded, bytes) = part.binary()?;
        let raw_resource =
            normalization.policy.shape == ResultShape::Raw && part.kind == PartKind::Resource;
        let declared = part.declared_mime().unwrap_or(OCTET_STREAM);
        let (mime, url) = match raw_resource {
            true => {
                let mime = raw_mime(&bytes);
                (mime, retention.url(mime, &bytes))
            }
            // Images use the same full-data-URI hash as worker attachment caches.
            false => (declared, retention.url_for_encoded(declared, encoded)),
        };
        Some(Self {
            mime: mime.to_string(),
            url,
            bytes,
        })
    }

    fn link(&self, part: &ContentPart) -> Value {
        part.link(&self.url, &self.mime, &self.bytes)
    }
}

/// A replacement within `budget` serialized bytes, or `None` when only the
/// aggregate summary can represent this part.
pub(super) async fn replace_part(
    original: &Value,
    budget: usize,
    normalization: &Normalization<'_>,
) -> Option<Value> {
    // Callers check [`may_replace`] first; this keeps user-only parts out
    // even if one doesn't.
    if is_user_only_block(original) {
        return None;
    }
    let part = ContentPart::parse(original)?;
    match part.text() {
        Some(_) => preview_text_part(part, budget, normalization).await,
        None => link_binary_part(&part, budget, normalization).await,
    }
}

async fn preview_text_part(
    part: ContentPart,
    budget: usize,
    normalization: &Normalization<'_>,
) -> Option<Value> {
    let text = part.text()?;
    let policy = normalization.policy;
    let plan = TextPlan::new(&part, normalization);
    // Upload only once the reference is known to fit; otherwise the
    // aggregate summary takes over and this copy would be orphaned.
    if !plan.fits(&part, budget) {
        return None;
    }
    let TextPlan {
        mime,
        mut url,
        mut notice,
    } = plan;
    let stored = match (normalization.retention, &url) {
        (Some(retention), Some(candidate)) => {
            retention.put(candidate, &mime, text.as_bytes()).await
        }
        _ => true,
    };
    if !stored {
        url = None;
        notice = exceeded_notice("Result part", policy.max_bytes, text.len(), &mime, None);
    }
    FitJob {
        source: text.into(),
        mime,
        policy,
        url: url.map(|url| url.to_string()),
        notice,
        budget,
        wrap: Box::new(move |text| part.with_text(text)),
    }
    .run()
    .await
}

/// `subject` names what was replaced, e.g. "Result part".
pub(super) fn exceeded_notice(
    subject: &str,
    max_bytes: usize,
    size: usize,
    mime: &str,
    url: Option<&CidUrl>,
) -> String {
    let url = url.map(ToString::to_string);
    result_limit_notice(subject, max_bytes, size, mime, url.as_deref())
}

async fn link_binary_part(
    part: &ContentPart,
    budget: usize,
    normalization: &Normalization<'_>,
) -> Option<Value> {
    let retention = normalization.retention?;
    let plan = BinaryPlan::new(part, normalization)?;
    let link = plan.link(part);
    if serialized_len(&link) > budget {
        return None;
    }
    retention
        .put(&plan.url, &plan.mime, &plan.bytes)
        .await
        .then_some(link)
}
