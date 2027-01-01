//! The permissions `docs/deployment/tools.md` lists for `create_attachment`
//! are enough. Without one of them a call still works but waits for a reply
//! that never comes, so a missing subject would go unnoticed elsewhere.
use anyhow::{Context, Result};
use async_nats::jetstream::{self, kv};
use harnx_blob_store::{
    create_or_open_attachments_bucket, file_attachment::FileUpload, resolve, FileAttachmentStore,
};
use harnx_core::{cid_url::SessionRef, require_nextest};
use harnx_test_bins::spawn_configured_nats_server;

const GRANTS: &[&str] = &[
    "$JS.API.STREAM.CREATE.OBJ_harnx_attachments",
    "$JS.API.STREAM.INFO.OBJ_harnx_attachments",
    "$JS.API.STREAM.MSG.GET.OBJ_harnx_attachments",
    "$JS.API.DIRECT.GET.OBJ_harnx_attachments.>",
    "$O.harnx_attachments.>",
    "$JS.API.STREAM.INFO.KV_harnx_sessions",
    "$JS.API.STREAM.MSG.GET.KV_harnx_sessions",
];

/// `admin` may do anything and is also who the fixture's own check connects as.
fn broker_config(granted: &[String]) -> String {
    let granted = granted.join("\", \"");
    format!(
        r#"no_auth_user: admin
        authorization {{ users: [
          {{ user: admin, password: unused }},
          {{ user: fs, password: test, permissions: {{
            publish: ["{granted}"], subscribe: ["_INBOX.>"] }} }}
        ] }}"#
    )
}

#[tokio::test]
async fn documented_permissions_store_a_file_and_touch_activity_but_not_metadata() -> Result<()> {
    require_nextest();
    let session = SessionRef::new(Some("coder".into()), "abc123".into())?;
    let prefix = format!("sessions/{}", session.owner());
    // Only a test can name one session's key: session keys have no dots, so no
    // wildcard matches the activity records without the metadata.
    let mut granted: Vec<_> = GRANTS.iter().map(ToString::to_string).collect();
    granted.push(format!("$KV.harnx_sessions.{prefix}/activity"));
    let broker = spawn_configured_nats_server(&broker_config(&granted))
        .await?
        .context("nats-server required")?;
    let admin = jetstream::new(async_nats::connect(broker.url()).await?);
    create_or_open_attachments_bucket(&admin, 1).await?;
    let sessions = admin
        .create_key_value(kv::Config {
            bucket: "harnx_sessions".into(),
            ..Default::default()
        })
        .await?;
    let metadata = format!("{prefix}/meta");
    sessions.put(&metadata, "original".into()).await?;

    let (violations_tx, mut violations) = tokio::sync::mpsc::unbounded_channel();
    let client = async_nats::ConnectOptions::new()
        .user_and_password("fs".into(), "test".into())
        .event_callback(move |event| {
            let violations_tx = violations_tx.clone();
            async move {
                if matches!(event, async_nats::Event::ServerError(_)) {
                    let _ = violations_tx.send(event.to_string());
                }
            }
        })
        .connect(broker.url())
        .await?;
    let bytes = vec![0xff; 300_000];
    let upload = FileUpload {
        path: "a.bin".into(),
        mime_type: None,
        bytes: bytes.clone(),
    };
    let stored = FileAttachmentStore::new(jetstream::new(client.clone()), 1)
        .store(&session, upload)
        .await?;
    assert_eq!(resolve(&admin, &stored.url).await?.bytes, bytes);
    let activity = sessions.get(format!("{prefix}/activity")).await?;
    assert!(activity.is_some(), "activity was not recorded");

    // The first refusal the broker reports is the one provoked here, so
    // nothing above was refused.
    let subject = format!("$KV.harnx_sessions.{metadata}");
    client.publish(subject.clone(), "forged".into()).await?;
    client.flush().await?;
    let violation = violations.recv().await.context("no refusal")?;
    assert!(violation.contains(&subject), "{violation}");
    assert_eq!(
        sessions.get(&metadata).await?.context("metadata")?,
        "original"
    );
    Ok(())
}
