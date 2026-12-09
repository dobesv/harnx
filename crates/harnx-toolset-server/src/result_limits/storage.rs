//! Session-owned uploads reuse the serving connection and broker chunk ceiling.
//! Storage failures are logged and degrade to "original not retained".

use async_nats::jetstream;
use base64::{engine::general_purpose::STANDARD, Engine};
use harnx_blob_store::media::{AttachmentsBucket, MediaBlob};
use harnx_core::{
    attachments::cid_for_data_url_with_session,
    cid_url::{CidUrl, SessionRef},
};
use tokio::sync::OnceCell;

pub(super) struct Storage {
    jetstream: jetstream::Context,
    replicas: usize,
    bucket: OnceCell<AttachmentsBucket>,
}

impl Storage {
    pub(super) fn new(jetstream: jetstream::Context, replicas: usize) -> Self {
        Self {
            jetstream,
            replicas,
            bucket: OnceCell::new(),
        }
    }

    /// `None` (with a warning) when the attachments bucket can't be opened.
    pub(super) async fn retention<'a>(&'a self, session: &'a SessionRef) -> Option<Retention<'a>> {
        let opened = self
            .bucket
            .get_or_try_init(|| async {
                harnx_blob_store::create_or_open_attachments_bucket(&self.jetstream, self.replicas)
                    .await
            })
            .await;
        let store = opened
            .inspect_err(|error| {
                log::warn!(
                    "oversized tool result not retained: attachment storage unavailable: {error:#}"
                );
            })
            .ok()?;
        let _ = harnx_blob_store::touch_activity(&self.jetstream, &session.owner()).await;
        Some(Retention {
            session,
            store,
            // A valid broker ceiling can be below async-nats' 128 KiB default.
            max_chunk_bytes: self.jetstream.client().server_info().max_payload,
        })
    }
}

/// Upload capability for one invoking session.
pub(super) struct Retention<'a> {
    session: &'a SessionRef,
    store: &'a AttachmentsBucket,
    max_chunk_bytes: usize,
}

impl Retention<'_> {
    /// The session-owned URL for `bytes` stored as `mime`. Attachment CIDs
    /// hash the full data URI, the convention worker attachment caches use.
    pub(super) fn url(&self, mime: &str, bytes: &[u8]) -> CidUrl {
        self.url_for_encoded(mime, &STANDARD.encode(bytes))
    }

    pub(super) fn url_for_encoded(&self, mime: &str, encoded: &str) -> CidUrl {
        data_url_cid(self.session, mime, encoded)
    }

    /// Store `bytes` and return its URL, or `None` (with a warning) on failure.
    pub(super) async fn store(&self, mime: &str, bytes: &[u8]) -> Option<CidUrl> {
        let url = self.url(mime, bytes);
        self.put(&url, mime, bytes).await.then_some(url)
    }

    pub(super) async fn put(&self, url: &CidUrl, mime: &str, bytes: &[u8]) -> bool {
        let blob = MediaBlob {
            url,
            bytes,
            mime_type: mime,
        };
        harnx_blob_store::media::put_media_with_chunk_limit(self.store, blob, self.max_chunk_bytes)
            .await
            // The error chain names the session-owned object key, so it
            // stays out of routine logs.
            .inspect_err(|_| {
                log::warn!("oversized tool result not retained: attachment write failed");
            })
            .is_ok()
    }
}

fn data_url_cid(session: &SessionRef, mime: &str, encoded: &str) -> CidUrl {
    CidUrl::parse(&cid_for_data_url_with_session(
        session,
        &format!("data:{mime};base64,{encoded}"),
    ))
    .expect("canonical media CID")
}
