//! Keep an oversized runtime tool output as a session attachment and present
//! a bounded preview of it.
//!
//! Runtime tools that are costly to re-run (script tools, session meta) use
//! this instead of a central offload (R1 of #3128): each tool decides what its
//! original is and how the preview sits in its own result shape. The notice,
//! recovery hint and preview come from `harnx_toolset_server::result_limits`,
//! so a retained script-tool result reads the same as a bridged MCP one.

use std::sync::Arc;

use harnx_toolset_server::output_policy::{OutputPolicy, ResultShape};
use harnx_toolset_server::result_limits::{result_limit_notice, text_mime, FitJob};
use serde_json::Value;

use crate::bash_inner::media::MediaStore;

/// Serialized bytes a runtime tool result may take, the same cap the
/// toolset wrappers default to.
pub(crate) const MAX_RESULT_BYTES: usize = harnx_core::safety::DEFAULT_MAX_BYTES;

/// Compact JSON length of `value`, the measure every cap here uses.
pub(crate) fn serialized_len(value: &Value) -> usize {
    serde_json::to_vec(value).map_or(usize::MAX, |bytes| bytes.len())
}

/// An oversized text original, stored when a media store accepted it.
pub(crate) struct OversizedText {
    source: Arc<str>,
    mime: String,
    url: Option<String>,
    notice: String,
}

/// What to retain and how to describe it.
pub(crate) struct OversizedSource<'a> {
    /// What was replaced, e.g. "Script tool output"; starts the notice.
    pub subject: &'a str,
    /// The exact text to store; the preview's byte ranges refer to it.
    pub text: &'a str,
    /// Storage MIME type; `None` detects JSON, NDJSON, YAML or Markdown and
    /// falls back to `text/plain`, so `attachment_read` outlines what the
    /// preview outlined.
    pub mime: Option<&'a str>,
    /// Extra sentence for the notice, e.g. that the original is partial.
    pub label: Option<String>,
}

impl OversizedText {
    /// Store `source.text` through `store`. A missing store or a failed write
    /// is not an error: the notice then says the original was not retained.
    pub(crate) async fn retain(
        store: Option<&dyn MediaStore>,
        source: OversizedSource<'_>,
    ) -> Self {
        let mime = match source.mime {
            Some(mime) => mime.to_owned(),
            None => text_mime(ResultShape::Auto, None, source.text),
        };
        let url = match store {
            Some(store) => store_text(store, source.text, &mime).await,
            None => None,
        };
        let mut notice = result_limit_notice(
            source.subject,
            MAX_RESULT_BYTES,
            source.text.len(),
            &mime,
            url.as_deref(),
        );
        if let Some(label) = source.label {
            notice.push('\n');
            notice.push_str(&label);
        }
        Self {
            source: source.text.into(),
            mime,
            url,
            notice,
        }
    }

    /// The MIME type the original is (or would have been) stored as.
    pub(crate) fn mime(&self) -> &str {
        &self.mime
    }

    /// The stored original's `cid:` URL.
    pub(crate) fn url(&self) -> Option<&str> {
        self.url.as_deref()
    }

    /// The largest `wrap(notice + preview)` whose serialization fits
    /// `budget`, or `None` when even `wrap(notice)` doesn't fit, so the caller
    /// can shed other fields (e.g. stderr) and try again.
    pub(crate) async fn fit(
        &self,
        budget: usize,
        wrap: impl Fn(String) -> Value + Send + 'static,
    ) -> Option<Value> {
        FitJob {
            source: self.source.clone(),
            mime: self.mime.clone(),
            policy: OutputPolicy::default(),
            url: self.url.clone(),
            notice: self.notice.clone(),
            budget,
            wrap: Box::new(wrap),
        }
        .run()
        .await
    }
}

async fn store_text(store: &dyn MediaStore, text: &str, mime: &str) -> Option<String> {
    let data_url = format!(
        "data:{mime};base64,{}",
        harnx_core::crypto::base64_encode(text.as_bytes())
    );
    match store.store(&data_url).await {
        Ok(stored) => Some(stored.cid),
        // The error chain names the session-owned object key, so it stays
        // out of routine logs.
        Err(_) => {
            log::warn!("oversized tool output was not retained: attachment storage failed");
            None
        }
    }
}

/// In-memory and failing `MediaStore`s for tests of retaining adopters.
#[cfg(test)]
pub(crate) mod test_support {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use anyhow::{bail, Result};
    use harnx_core::attachments::cid_for_data_url_with_session;
    use harnx_core::cid_url::SessionRef;

    use crate::bash_inner::media::MediaStore;
    use crate::nats_attachments::ExternalizedAttachment;

    pub(crate) fn owner() -> SessionRef {
        SessionRef::new(Some("pantheon/atlas".into()), "scripttool1".into()).unwrap()
    }

    #[derive(Default)]
    pub(crate) struct MemoryStore(Mutex<HashMap<String, (Vec<u8>, String)>>);

    #[async_trait::async_trait]
    impl MediaStore for MemoryStore {
        async fn store(&self, data_url: &str) -> Result<ExternalizedAttachment> {
            let (mime_type, bytes) = crate::nats_attachments::parse_data_url(data_url)?;
            let cid = cid_for_data_url_with_session(&owner(), data_url);
            let size = bytes.len();
            let stored = (bytes, mime_type.clone());
            self.0.lock().unwrap().insert(cid.clone(), stored);
            Ok(ExternalizedAttachment {
                cid,
                mime_type,
                size,
            })
        }
    }

    impl MemoryStore {
        /// The bytes and MIME type stored under `url`.
        pub(crate) fn get(&self, url: &str) -> (Vec<u8>, String) {
            self.0.lock().unwrap().get(url).cloned().expect("stored")
        }

        pub(crate) fn is_empty(&self) -> bool {
            self.0.lock().unwrap().is_empty()
        }
    }

    pub(crate) struct FailingStore;

    /// The first `cid:media:` URL in a preview.
    pub(crate) fn cid_in(text: &str) -> String {
        let start = text.find("cid:media:").expect("cid: URL in preview");
        let url: String = text[start..]
            .chars()
            .take_while(|c| !c.is_whitespace() && !matches!(c, '"' | ']'))
            .collect();
        url.trim_end_matches('.').to_owned()
    }

    #[async_trait::async_trait]
    impl MediaStore for FailingStore {
        async fn store(&self, _data_url: &str) -> Result<ExternalizedAttachment> {
            bail!("object store unavailable")
        }
    }
}
