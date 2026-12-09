//! Previews for results a wrapper has already judged oversized and whose
//! retained original is one fixed text serialization of its own choosing.

use harnx_core::cid_url::SessionRef;
use serde_json::{Map, Value};

use super::{
    aggregate::{minimal, with_text},
    parts::exceeded_notice,
    presentation::{text_mime, FitJob},
    ResultLimits,
};

impl ResultLimits {
    /// Bound `text` as a text-only `CallToolResult` within the `max_bytes` of
    /// `tool`'s policy, retaining `text` itself as the original. `mime` is
    /// what the wrapper knows `text` to be; under the `auto` shape it wins
    /// over detection.
    ///
    /// The wrapper decides that the result overflows, for example because
    /// another projection of it (such as `structuredContent`) is too large,
    /// so this always previews, even when `text` alone would fit. The reply
    /// never carries `structuredContent` and is never an error.
    pub async fn preview_tool_text(
        &self,
        tool: &str,
        text: &str,
        mime: Option<&str>,
        session: Option<&SessionRef>,
    ) -> Value {
        let policy = self.policies.for_tool(tool);
        let retention = self.retention(policy, session).await;
        let mime = text_mime(policy.shape, mime, text);
        let url = match &retention {
            Some(retention) => retention.store(&mime, text.as_bytes()).await,
            None => None,
        };
        let notice = exceeded_notice("Result", policy.max_bytes, text.len(), &mime, url.as_ref());
        let envelope = Map::from_iter([("isError".to_owned(), Value::Bool(false))]);
        let wrap_envelope = envelope.clone();
        let retained = url.is_some();
        let job = FitJob {
            source: text.into(),
            mime,
            policy,
            url: url.map(|url| url.to_string()),
            notice,
            budget: policy.max_bytes,
            wrap: Box::new(move |text| with_text(&wrap_envelope, text)),
        };
        match job.run().await {
            Some(result) => result,
            None => minimal(&envelope, retained),
        }
    }
}
