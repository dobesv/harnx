// SPDX-License-Identifier: MIT OR Apache-2.0

//! `NatsPlanSource` against a real broker: buckets are never created, items
//! carry their own KV revisions and attachments are discovered from links.

use async_nats::jetstream;
use harnx_blob_store::plans::{
    self, NoteDocument, NoteFrontMatter, PlanDocument, PlanFrontMatter, TaskDocument,
    TaskFrontMatter,
};
use harnx_core::cid_url::{CidUrl, PlanItem, SessionRef};
use harnx_review::plan_source::{
    NatsPlanSource, PlanContent, PlanItemKind, PlanSource, PlanSourceError, PlanUrl,
};
use sha2::{Digest, Sha256};

const HTML: &[u8] = b"<!doctype html><title>Mockup</title><p>Plan mockup</p>\n";

fn plan_url(session: &SessionRef, item: PlanItem) -> CidUrl {
    CidUrl::Plan {
        session: session.clone(),
        slug: "review-me".into(),
        item,
    }
}

fn task_content(plan: &CidUrl, body: &str) -> String {
    plans::serialize_task(&TaskDocument {
        front: TaskFrontMatter {
            id: "t1".into(),
            title: "Build the thing".into(),
            summary: None,
            author: None,
            assignee: None,
            executor: None,
            tags: vec![],
            plan: plan.to_string(),
            status: "open".into(),
            created_at: "2026-01-02T00:00:00Z".into(),
            updated_at: None,
            dependencies: vec![],
        },
        body: body.into(),
    })
    .unwrap()
}

fn index_content() -> String {
    plans::serialize_plan(&PlanDocument {
        front: PlanFrontMatter {
            id: "review-me".into(),
            title: Some("Review me".into()),
            created_at: "2026-01-01T00:00:00Z".into(),
            ..Default::default()
        },
        body: "# Review me\n\nGoals.\n".into(),
    })
    .unwrap()
}

fn note_content(media_url: &CidUrl) -> String {
    plans::serialize_note(&NoteDocument {
        front: NoteFrontMatter {
            id: "n1".into(),
            summary: Some("Findings".into()),
            author: None,
            created_at: "2026-01-03T00:00:00Z".into(),
            updated_at: None,
        },
        body: format!("Same mockup again: {media_url}\n"),
    })
    .unwrap()
}

/// The loaded plan lists the index, task and note in that order, each with its title.
fn assert_items(content: &PlanContent, [index, task, note]: [&CidUrl; 3]) {
    let summary: Vec<_> = content
        .items
        .iter()
        .map(|item| (item.kind, item.url.clone(), item.title.clone()))
        .collect();
    assert_eq!(
        summary,
        vec![
            (PlanItemKind::Index, index.to_string(), "Review me".into()),
            (
                PlanItemKind::Task,
                task.to_string(),
                "Build the thing".into()
            ),
            (PlanItemKind::Note, note.to_string(), "Findings".into()),
        ]
    );
}

/// Attachment reads return the stored bytes, refuse oversized objects and report missing ones.
async fn assert_attachment_reads(source: &NatsPlanSource, session: &SessionRef, media: &CidUrl) {
    let bytes = source.attachment(media, 1024).await.unwrap();
    assert_eq!(bytes.mime_type, "text/html");
    assert_eq!(bytes.bytes, HTML);
    assert!(matches!(
        source.attachment(media, 8).await,
        Err(PlanSourceError::TooLarge { .. })
    ));
    let missing = harnx_blob_store::media_cid_url(session, &"0".repeat(64));
    assert!(matches!(
        source.attachment(&missing, 1024).await,
        Err(PlanSourceError::NotFound(_))
    ));
}

#[tokio::test]
async fn nats_plan_source_reads_items_and_linked_attachments() {
    let Some(broker) = harnx_test_bins::spawn_nats_server().await.unwrap() else {
        return;
    };
    let client = async_nats::connect(broker.url()).await.unwrap();
    let js = jetstream::new(client);
    let source = NatsPlanSource::new(js.clone());

    let session = SessionRef::new(Some("pantheon/daedalus".into()), "abcDEF".into()).unwrap();
    let index_url = plan_url(&session, PlanItem::Index);
    let plan = PlanUrl::parse(&index_url.to_string()).unwrap();

    // Without buckets the store is unavailable, and reading must not create them.
    assert!(matches!(
        source.load(&plan).await,
        Err(PlanSourceError::Unavailable)
    ));
    assert!(harnx_blob_store::optional_plans_bucket(&js)
        .await
        .unwrap()
        .is_none());
    assert!(harnx_blob_store::optional_attachments_bucket(&js)
        .await
        .unwrap()
        .is_none());

    let store = harnx_blob_store::ensure_plans_bucket(&js, 1).await.unwrap();
    assert!(matches!(
        source.load(&plan).await,
        Err(PlanSourceError::NotFound(_))
    ));

    let hash: String = Sha256::digest(HTML)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let media_url = harnx_blob_store::media_cid_url(&session, &hash);
    let task_url = plan_url(&session, PlanItem::Task("t1".into()));
    let note_url = plan_url(&session, PlanItem::Note("n1".into()));

    let index_content = index_content();
    let index_revision = plans::create_document(&store, &index_url, &index_content)
        .await
        .unwrap();
    let task_body = format!("Mockup: [mockup]({media_url}).\n");
    let task_revision =
        plans::create_document(&store, &task_url, &task_content(&index_url, &task_body))
            .await
            .unwrap();
    plans::create_document(&store, &note_url, &note_content(&media_url))
        .await
        .unwrap();

    // Links exist but the attachments bucket doesn't: the plan still loads, with the
    // attachment listed without metadata and marked unreadable rather than missing.
    let content = source.load(&plan).await.unwrap();
    assert_eq!(content.attachments.len(), 1);
    assert_eq!(content.attachments[0].url, media_url.to_string());
    assert_eq!(content.attachments[0].mime_type, None);
    assert_eq!(content.attachments[0].size, None);
    assert!(content.attachments[0].unavailable);
    let version = source.text_version(&plan).await.unwrap();
    assert_eq!(version, content.version());
    let attachments = harnx_blob_store::create_or_open_attachments_bucket(&js, 1)
        .await
        .unwrap();
    harnx_blob_store::put_media(&attachments, &media_url, HTML, "text/html")
        .await
        .unwrap();

    let content = source.load(&plan).await.unwrap();
    assert_eq!(content.plan_url, index_url.to_string());
    assert_items(&content, [&index_url, &task_url, &note_url]);
    assert_eq!(content.items[0].content, index_content);
    assert_eq!(content.items[0].revision, index_revision);
    assert_eq!(content.items[1].revision, task_revision);
    assert_eq!(content.attachments.len(), 1);
    let attachment = &content.attachments[0];
    assert_eq!(attachment.url, media_url.to_string());
    assert_eq!(attachment.mime_type.as_deref(), Some("text/html"));
    assert_eq!(attachment.size, Some(HTML.len() as u64));
    assert!(!attachment.unavailable);
    assert_eq!(
        attachment.referenced_by,
        vec![task_url.to_string(), note_url.to_string()]
    );

    // Editing the task moves only the task's revision and content.
    let edited = plans::update_document(&store, &task_url, |current| {
        Ok(current.replace("Mockup:", "Updated mockup:"))
    })
    .await
    .unwrap();
    let after = source.load(&plan).await.unwrap();
    assert_eq!(after.items[0].content, index_content);
    assert_eq!(after.items[0].revision, index_revision);
    assert_eq!(after.items[1].revision, edited.revision);
    assert_ne!(after.items[1].revision, task_revision);
    assert!(after.items[1].content.contains("Updated mockup:"));
    let edited_version = source.text_version(&plan).await.unwrap();
    assert_eq!(edited_version, after.version());
    assert_ne!(edited_version, version);
    assert_eq!(source.item(&task_url).await.unwrap(), after.items[1]);

    assert_attachment_reads(&source, &session, &media_url).await;
    assert!(matches!(
        source
            .item(&plan_url(&session, PlanItem::Task("gone".into())))
            .await,
        Err(PlanSourceError::NotFound(_))
    ));
}
