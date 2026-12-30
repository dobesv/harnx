// SPDX-License-Identifier: MIT OR Apache-2.0

//! [`NatsPlanSource`]: plan content read from the broker's `harnx_plans` KV bucket and the
//! attachments object store.

use async_nats::jetstream::{self, object_store};
use async_trait::async_trait;
use futures_util::{stream, StreamExt as _};
use harnx_blob_store::{media::AttachmentsBucket, plans};
use harnx_core::cid_url::{CidUrl, PlanItem};

use super::{
    links::attachment_links, AttachmentBytes, AttachmentInfo, ItemContent, PlanContent,
    PlanItemKind, PlanOrigin, PlanSource, PlanSourceError, PlanUrl,
};

/// [`PlanSource`] over the broker's plan KV bucket and attachments store.
#[derive(Clone)]
pub struct NatsPlanSource {
    jetstream: jetstream::Context,
}

impl NatsPlanSource {
    pub fn new(jetstream: jetstream::Context) -> Self {
        Self { jetstream }
    }

    async fn plans(&self) -> Result<async_nats::jetstream::kv::Store, PlanSourceError> {
        harnx_blob_store::optional_plans_bucket(&self.jetstream)
            .await
            .map_err(PlanSourceError::Read)?
            .ok_or(PlanSourceError::Unavailable)
    }

    async fn attachments(&self) -> Result<AttachmentsBucket, PlanSourceError> {
        harnx_blob_store::optional_attachments_bucket(&self.jetstream)
            .await
            .map_err(PlanSourceError::Read)?
            .ok_or(PlanSourceError::Unavailable)
    }

    /// Store metadata for each linked attachment, in link order. The attachments bucket is
    /// opened only when there is a link, so a plan without attachments loads on a broker
    /// that has no attachments store. Metadata is best effort: a missing bucket or a failed
    /// lookup leaves that attachment without type and size instead of failing the plan.
    async fn linked_attachments(&self, links: Vec<(CidUrl, Vec<String>)>) -> Vec<AttachmentInfo> {
        let bucket = match links.is_empty() {
            true => None,
            false => self.attachments().await.inspect_err(warn_bucket).ok(),
        };
        stream::iter(links)
            .map(|(url, referenced_by)| {
                let bucket = bucket.as_deref();
                async move {
                    let (mime_type, size, unavailable) = match attachment_info(bucket, &url).await {
                        Lookup::Found { mime_type, size } => (Some(mime_type), Some(size), false),
                        Lookup::Missing => (None, None, false),
                        Lookup::Unavailable => (None, None, true),
                    };
                    AttachmentInfo {
                        url: url.to_string(),
                        mime_type,
                        size,
                        referenced_by,
                        unavailable,
                    }
                }
            })
            .buffered(ATTACHMENT_LOOKUPS)
            .collect()
            .await
    }
}

/// Attachment metadata lookups in flight at once while loading a plan.
const ATTACHMENT_LOOKUPS: usize = 8;
/// How long one attachment metadata lookup may take before it's reported as unknown.
const ATTACHMENT_LOOKUP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

fn warn_bucket(error: &PlanSourceError) {
    if !matches!(error, PlanSourceError::Unavailable) {
        eprintln!(
            "harnx-review plan warning: opening the attachments store failed; showing plan attachments without metadata: {error}"
        );
    }
}

#[async_trait]
impl PlanSource for NatsPlanSource {
    async fn load(&self, plan: &PlanUrl) -> Result<PlanContent, PlanSourceError> {
        let items = plan_items(&self.plans().await?, plan).await?;
        let attachments = self.linked_attachments(attachment_links(&items)).await;
        Ok(nats_content(plan, items, attachments))
    }

    async fn text_version(&self, plan: &PlanUrl) -> Result<String, PlanSourceError> {
        let items = plan_items(&self.plans().await?, plan).await?;
        Ok(nats_content(plan, items, Vec::new()).version())
    }

    async fn linked_attachment(
        &self,
        plan: &PlanUrl,
        url: &CidUrl,
    ) -> Result<Option<AttachmentInfo>, PlanSourceError> {
        let items = plan_items(&self.plans().await?, plan).await?;
        let links = attachment_links(&items)
            .into_iter()
            .filter(|(link, _)| link == url)
            .collect();
        Ok(self.linked_attachments(links).await.pop())
    }

    async fn item(&self, url: &CidUrl) -> Result<ItemContent, PlanSourceError> {
        if !matches!(url, CidUrl::Plan { .. }) {
            return Err(PlanSourceError::InvalidUrl);
        }
        let store = self.plans().await?;
        let document = plans::get_document(&store, url)
            .await
            .map_err(PlanSourceError::Read)?
            .ok_or_else(|| PlanSourceError::NotFound(url.to_string()))?;
        Ok(item_content(url.clone(), document))
    }

    async fn attachment(
        &self,
        url: &CidUrl,
        max_bytes: u64,
    ) -> Result<AttachmentBytes, PlanSourceError> {
        if !matches!(url, CidUrl::Media { .. }) {
            return Err(PlanSourceError::InvalidUrl);
        }
        let bucket = self.attachments().await?;
        match harnx_blob_store::media::get_media_bounded(&bucket, url, max_bytes).await {
            Ok(Some((bytes, mime_type))) => Ok(AttachmentBytes { mime_type, bytes }),
            Ok(None) => Err(PlanSourceError::NotFound(url.to_string())),
            // qual:allow(coupling, deh) reason: "get_media_bounded reports an oversized object as a typed BlobTooLarge inside anyhow; the downcast is how harnx-blob-store callers tell it from a read failure."
            Err(error) => match error.downcast_ref::<harnx_blob_store::BlobTooLarge>() {
                Some(too_large) => Err(PlanSourceError::TooLarge {
                    size: too_large.size_bytes as u64,
                    max: max_bytes,
                }),
                None => Err(PlanSourceError::Read(error)),
            },
        }
    }
}

fn nats_content(
    plan: &PlanUrl,
    items: Vec<ItemContent>,
    attachments: Vec<AttachmentInfo>,
) -> PlanContent {
    PlanContent {
        plan_url: plan.to_string(),
        origin: PlanOrigin::Nats,
        items,
        attachments,
    }
}

/// The plan's index, then its tasks and notes in [`sort_key`] order.
async fn plan_items(
    store: &async_nats::jetstream::kv::Store,
    plan: &PlanUrl,
) -> Result<Vec<ItemContent>, PlanSourceError> {
    let index = plans::get_document(store, plan.as_cid())
        .await
        .map_err(PlanSourceError::Read)?
        .ok_or_else(|| PlanSourceError::NotFound(plan.to_string()))?;
    let prefix = plans::plan_prefix(plan.as_cid()).map_err(PlanSourceError::Read)?;
    let documents = plans::list_documents(store, &prefix)
        .await
        .map_err(PlanSourceError::Read)?;
    let mut children: Vec<_> = documents
        .into_iter()
        .filter_map(|(key, document)| {
            child_url(plan.as_cid(), &prefix, &key).map(|url| item_content(url, document))
        })
        .map(|item| (sort_key(&item), item))
        .collect();
    children.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(std::iter::once(item_content(plan.as_cid().clone(), index))
        .chain(children.into_iter().map(|(_, item)| item))
        .collect())
}

/// What one attachment metadata lookup found.
#[cfg_attr(test, derive(Debug, PartialEq))]
enum Lookup {
    Found {
        mime_type: String,
        size: u64,
    },
    Missing,
    /// No bucket, a broker error or a timeout (logged). One bad lookup doesn't fail the plan.
    Unavailable,
}

async fn attachment_info(bucket: Option<&object_store::ObjectStore>, url: &CidUrl) -> Lookup {
    let Some(bucket) = bucket else {
        return Lookup::Unavailable;
    };
    let info = tokio::time::timeout(ATTACHMENT_LOOKUP_TIMEOUT, bucket.info(&url.kv_key())).await;
    classify(info.ok(), url)
}

/// Classify a metadata lookup result; `None` means it timed out.
fn classify(
    info: Option<Result<object_store::ObjectInfo, object_store::InfoError>>,
    url: &CidUrl,
) -> Lookup {
    match info {
        Some(Ok(info)) if info.deleted => Lookup::Missing,
        Some(Ok(info)) => Lookup::Found {
            mime_type: harnx_blob_store::media::media_content_type(&info).to_owned(),
            size: info.size as u64,
        },
        Some(Err(error)) if error.kind() == object_store::InfoErrorKind::NotFound => {
            Lookup::Missing
        }
        Some(Err(error)) => {
            eprintln!(
                "harnx-review plan warning: reading attachment {url} metadata failed: {error}"
            );
            Lookup::Unavailable
        }
        None => {
            eprintln!("harnx-review plan warning: reading attachment {url} metadata timed out");
            Lookup::Unavailable
        }
    }
}

/// Map a listed KV key (`plan/<owner>/<slug>/tasks/<id>`) back to its URL.
fn child_url(plan: &CidUrl, prefix: &str, key: &str) -> Option<CidUrl> {
    let CidUrl::Plan { session, slug, .. } = plan else {
        return None;
    };
    let item = match key.strip_prefix(prefix)?.split_once('/')? {
        ("tasks", id) => PlanItem::Task(id.to_owned()),
        ("notes", id) => PlanItem::Note(id.to_owned()),
        _ => return None,
    };
    let url = CidUrl::Plan {
        session: session.clone(),
        slug: slug.clone(),
        item,
    };
    // Re-parse so a malformed stored key never yields an unusable URL.
    CidUrl::parse(&url.to_string()).ok().filter(|u| *u == url)
}

fn item_content(url: CidUrl, document: plans::StoredDocument) -> ItemContent {
    let CidUrl::Plan { slug, item, .. } = &url else {
        unreachable!("plan item URLs are cid:plan URLs");
    };
    let (kind, title) = match item {
        PlanItem::Index => (
            PlanItemKind::Index,
            plans::parse_plan(&document.content)
                .ok()
                .and_then(|doc| non_empty(doc.front.title))
                .unwrap_or_else(|| slug.clone()),
        ),
        PlanItem::Task(id) => (
            PlanItemKind::Task,
            plans::parse_task(&document.content)
                .ok()
                .and_then(|doc| non_empty(Some(doc.front.title)))
                .unwrap_or_else(|| id.clone()),
        ),
        PlanItem::Note(id) => (
            PlanItemKind::Note,
            plans::parse_note(&document.content)
                .ok()
                .and_then(|doc| non_empty(doc.front.summary))
                .unwrap_or_else(|| id.clone()),
        ),
    };
    ItemContent {
        url: url.to_string(),
        kind,
        title,
        content: document.content,
        revision: document.revision,
    }
}

/// `text` trimmed, or `None` when that leaves nothing, so a blank title falls back to the id.
fn non_empty(text: Option<String>) -> Option<String> {
    text.map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
}

/// Tasks before notes, each by creation time and then id.
fn sort_key(item: &ItemContent) -> (u8, String, String) {
    let created = match item.kind {
        PlanItemKind::Index => None,
        PlanItemKind::Task => plans::parse_task(&item.content)
            .ok()
            .map(|doc| doc.front.created_at),
        PlanItemKind::Note => plans::parse_note(&item.content)
            .ok()
            .map(|doc| doc.front.created_at),
    };
    let rank = match item.kind {
        PlanItemKind::Index => 0,
        PlanItemKind::Task => 1,
        PlanItemKind::Note => 2,
    };
    (rank, created.unwrap_or_default(), item.url.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAN: &str = "cid:plan:pantheon%2Fdaedalus/ayLHiQ/plan-review-tooling";

    #[test]
    fn metadata_lookups_tell_missing_from_unreadable() {
        let url = CidUrl::parse(&format!(
            "cid:media:pantheon%2Fdaedalus/ayLHiQ/{}",
            "0".repeat(64)
        ))
        .unwrap();
        let object = |deleted| {
            Some(Ok(serde_json::from_value::<object_store::ObjectInfo>(
                serde_json::json!({"name": "x", "bucket": "b", "size": 5, "deleted": deleted}),
            )
            .unwrap()))
        };
        let failed = |kind| Some(Err(object_store::InfoError::new(kind)));
        assert!(matches!(
            classify(object(false), &url),
            Lookup::Found { size: 5, .. }
        ));
        assert_eq!(classify(object(true), &url), Lookup::Missing);
        assert_eq!(
            classify(failed(object_store::InfoErrorKind::NotFound), &url),
            Lookup::Missing
        );
        assert_eq!(
            classify(failed(object_store::InfoErrorKind::Other), &url),
            Lookup::Unavailable
        );
        assert_eq!(
            classify(failed(object_store::InfoErrorKind::TimedOut), &url),
            Lookup::Unavailable
        );
        // `None` is the lookup timing out.
        assert_eq!(classify(None, &url), Lookup::Unavailable);
    }

    #[test]
    fn child_url_maps_keys_back_to_item_urls() {
        let plan = PlanUrl::parse(PLAN).unwrap();
        let prefix = plans::plan_prefix(plan.as_cid()).unwrap();
        assert_eq!(
            child_url(plan.as_cid(), &prefix, &format!("{prefix}tasks/t1"))
                .unwrap()
                .to_string(),
            format!("{PLAN}/tasks/t1")
        );
        assert_eq!(
            child_url(plan.as_cid(), &prefix, &format!("{prefix}notes/n-1"))
                .unwrap()
                .to_string(),
            format!("{PLAN}/notes/n-1")
        );
        assert!(child_url(plan.as_cid(), &prefix, &format!("{prefix}plan")).is_none());
        assert!(child_url(plan.as_cid(), &prefix, &format!("{prefix}tasks/Bad_Id")).is_none());
    }

    #[test]
    fn blank_titles_fall_back() {
        assert_eq!(
            non_empty(Some("  Title \n".into())).as_deref(),
            Some("Title")
        );
        assert_eq!(non_empty(Some(" \t ".into())), None);
        assert_eq!(non_empty(None), None);
    }
}
