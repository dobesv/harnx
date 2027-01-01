//! Files stored by the filesystem server's `create_attachment`, read back by
//! the worker and the attachment tools. Each side computes or checks the
//! digest on its own, so only a test across them shows that they agree.
use crate::common::spawn_nats_server;

use anyhow::{Context, Result};
use harnx_attachment_tools::handlers::{attachment_read, AttachmentReadParams};
use harnx_blob_store::FileAttachmentStore;
use harnx_core::attachments::read_attachment_async;
use harnx_core::cid_url::{CidUrl, SessionRef};
use harnx_core::require_nextest;
use harnx_fs_tools::FsToolset;
use harnx_runtime::nats_attachments::{hydrate_attachment_refs, AttachmentLocation};
use harnx_tool_allow::ResolvedAllowlist;
use harnx_toolset::{ToolInvocation, ToolInvocationContext, Toolset};
use serde_json::json;

#[tokio::test]
async fn created_file_attachments_hydrate_cold_and_read_back() -> Result<()> {
    require_nextest();
    let server = spawn_nats_server().await?.context("nats-server required")?;
    let jetstream = async_nats::jetstream::new(async_nats::connect(server.url()).await?);
    let files = tempfile::tempdir()?;
    let mut allowlist = ResolvedAllowlist::new();
    allowlist.insert_rwx(files.path());
    let fs = FsToolset::new(allowlist)
        .with_attachment_store(FileAttachmentStore::new(jetstream.clone(), 1));
    let session = SessionRef::new(Some("coder".into()), "abc123".into())?;

    for (name, explicit, bytes) in [
        ("page.html", None, "<p>Crème brûlée</p>".as_bytes()),
        ("page.txt", Some("text/html; charset=utf-8"), b"<p>"),
        ("module.mjs", None, b"export default 1;"),
        ("graph.jsonld", None, b"[1, 2]"),
        ("logo.svg", None, b"<svg/>"),
        ("empty", None, b""),
        ("shot.png", None, b"\x89PNG\r\n\x1a\n\xff\0"),
        ("latin1.html", None, b"caf\xe9"),
    ] {
        let path = files.path().join(name);
        std::fs::write(&path, bytes)?;
        let created = fs
            .invoke_with_context(ToolInvocation {
                tool: "create_attachment".into(),
                args: json!({"path": path, "mime_type": explicit}),
                context: ToolInvocationContext {
                    invoking_session: Some(harnx_toolset::SessionRef {
                        agent: session.agent.clone(),
                        session_id: session.session_id.clone(),
                    }),
                    ..Default::default()
                },
                cancel: Default::default(),
            })
            .await?;
        let link = &created["content"][1];
        let url = link["uri"].as_str().context("resource link")?.to_owned();
        let mime_type = link["mimeType"].as_str().context("MIME type")?;
        // Only the file without an extension has no better type.
        assert_eq!(
            mime_type == "text/plain",
            name == "empty",
            "{name}: {mime_type}"
        );

        // An empty cache makes hydration download the bytes and check them.
        let cache = tempfile::tempdir()?;
        hydrate_attachment_refs(
            AttachmentLocation::new(&jetstream, 1, &session),
            cache.path(),
            std::slice::from_ref(&url),
        )
        .await
        .with_context(|| format!("hydrate {name}"))?;
        let CidUrl::Media { hash, .. } = CidUrl::parse(&url)? else {
            anyhow::bail!("not a media URL: {url}");
        };
        let cached = read_attachment_async(cache.path(), &hash).await?;
        assert_eq!(cached, (bytes.to_vec(), mime_type.to_owned()), "{name}");

        if let (true, Ok(text)) = (!bytes.is_empty(), std::str::from_utf8(bytes)) {
            let params: AttachmentReadParams = serde_json::from_value(json!({"url": url}))?;
            let read = attachment_read(&jetstream, params, Default::default()).await?;
            assert_ne!(read.is_error, Some(true), "{read:?}");
            let shown = serde_json::to_string(&read)?;
            assert!(shown.contains(text), "{name}: {shown}");
        }
    }
    Ok(())
}
