//! `create_attachment` through the real server binary and broker.
use super::attachment_host::AttachmentHost;
use super::*;
use harnx_blob_store::{optional_attachments_bucket, session_attachment_summary};
use harnx_core::cid_url::{CidUrl, SessionRef};

const AGENT: &str = "coder";
const SESSION: &str = "abc123";

fn session() -> SessionRef {
    SessionRef::new(Some(AGENT.to_string()), SESSION.to_string()).unwrap()
}

async fn create(host: &AttachmentHost, args: Value, script: bool) -> Result<ToolReply> {
    invoke_with(
        &host.client,
        &host.scope,
        ("create_attachment", args),
        |request| {
            request.parent_agent = Some(AGENT.to_string());
            request.parent_local_session_id = Some(SESSION.to_string());
            request.parent_session_id = Some(session().owner());
            if script {
                request
                    .capabilities
                    .insert(harnx_toolset::CAPABILITY_STRUCTURED_RESULT.to_string());
            }
        },
    )
    .await
}

fn success(reply: ToolReply) -> Result<Value> {
    let value = reply
        .result
        .map_err(|error| anyhow::anyhow!("create_attachment failed: {error:?}"))?;
    assert_content_envelope(&value);
    assert_eq!(value["isError"], false, "{value}");
    Ok(value)
}

/// Store `name` with `bytes` and return its URL and recorded MIME type.
async fn store(host: &AttachmentHost, name: &str, bytes: &[u8]) -> Result<(CidUrl, String)> {
    let path = host.root.path().join(name);
    std::fs::write(&path, bytes)?;
    let value = success(create(host, json!({"path": path}), false).await?)?;
    let link = &value["content"][1];
    assert_eq!(link["type"], "resource_link", "{value}");
    let url = link["uri"].as_str().context("link URL")?;
    let text = value["content"][0]["text"].as_str().context("text")?;
    assert!(text.contains(url), "{text}");
    let mime_type = link["mimeType"].as_str().context("link MIME type")?;
    let url = CidUrl::parse(url)?;
    assert_eq!(url.session(), &session());
    Ok((url, mime_type.to_string()))
}

#[tokio::test(flavor = "multi_thread")]
async fn create_attachment_round_trips_exact_bytes_through_write_attachment() -> Result<()> {
    let host = AttachmentHost::start().await?;
    // More than one NATS message, and not UTF-8.
    let large: Vec<u8> = (0..1_500_000_u32).map(|n| (n % 251) as u8).collect();
    let html = "<!doctype html>\r\n<p>Crème brûlée ☕</p>\n".as_bytes();
    for (name, bytes, mime_type) in [
        ("page.html", html, "text/html"),
        ("empty", b"".as_slice(), "text/plain"),
        ("large.bin", &large, "application/octet-stream"),
        ("code.ts", b"let x: number = 1;\n", "text/plain"),
        ("latin1.html", b"<p>caf\xe9</p>", "application/octet-stream"),
    ] {
        let (url, stored_mime) = store(&host, name, bytes).await?;
        assert_eq!(stored_mime, mime_type, "{name}");
        let blob = harnx_blob_store::resolve(&host.jetstream, &url).await?;
        assert_eq!(blob.mime_type, mime_type, "{name}");
        let copy = host.root.path().join(format!("copy/{name}"));
        host.write_attachment(&copy, &url.to_string()).await?;
        assert_eq!(std::fs::read(&copy)?, bytes, "{name}");
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn create_attachment_script_result_has_fields_and_no_file_bytes() -> Result<()> {
    let host = AttachmentHost::start().await?;
    let path = host.root.path().join("notes.html");
    std::fs::write(&path, "unmistakable-contents")?;
    let args = json!({"path": path, "mime_type": "text/markdown"});
    let value = success(create(&host, args, true).await?)?;
    let fields = value["structuredContent"].as_object().context("fields")?;
    assert_eq!(fields["mime_type"], "text/markdown");
    assert_eq!(fields["size"], 21);
    let url = fields["url"].as_str().context("url")?;
    CidUrl::parse(url)?;
    assert!(fields["message"].as_str().unwrap().contains(url));
    assert!(!value.to_string().contains("unmistakable-contents"));

    let schema = wait_for_registration(&host.client, &host.scope)
        .await?
        .tools
        .iter()
        .find(|tool| tool.name == "create_attachment")
        .and_then(|tool| tool.output_schema().cloned())
        .context("output schema")?;
    let declared = schema["properties"].as_object().context("properties")?;
    assert!(fields.keys().eq(declared.keys()), "{fields:?}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn create_attachment_rejections_store_nothing() -> Result<()> {
    let host = AttachmentHost::start().await?;
    let root = host.root.path();
    let outside = tempfile::tempdir()?;
    std::fs::write(outside.path().join("secret"), "secret")?;
    std::fs::write(root.join("page.html"), "<p>")?;
    std::fs::write(root.join("latin1"), b"\xe9")?;
    std::fs::File::create(root.join("huge"))?
        .set_len(harnx_core::safety::WRITE_MAX_BYTES as u64 + 1)?;
    let cases = vec![
        (json!({"path": outside.path().join("secret")}), "allow"),
        (json!({"path": root}), "directory"),
        (json!({"path": root.join("huge")}), "limit"),
        (json!({"path": root.join("absent")}), "absent"),
        (
            json!({"path": root.join("page.html"), "mime_type": "html"}),
            "Invalid mime_type",
        ),
        (
            json!({"path": root.join("latin1"), "mime_type": "text/html"}),
            "not valid UTF-8",
        ),
    ];
    #[cfg(unix)]
    let cases = {
        let mut cases = cases;
        std::os::unix::fs::symlink(outside.path().join("secret"), root.join("escape"))?;
        cases.push((json!({"path": root.join("escape")}), "allow"));
        // No writer, so a plain open would never return.
        let status = Command::new("mkfifo").arg(root.join("fifo")).status()?;
        assert!(status.success());
        cases.push((json!({"path": root.join("fifo")}), "regular file"));
        cases
    };
    let expect = |reply: ToolReply, expected: &str| match reply.result {
        Err(ToolErrorPayload::Recoverable(message)) => {
            assert!(message.contains(expected), "{expected}: {message}")
        }
        other => panic!("{expected}: expected a recoverable error, got {other:?}"),
    };
    for (args, expected) in cases {
        let reply = tokio::time::timeout(Duration::from_secs(20), create(&host, args, false));
        expect(reply.await??, expected);
    }
    // A caller the transport couldn't identify.
    let args = json!({"path": root.join("page.html")});
    let reply = invoke(&host.client, &host.scope, "create_attachment", args).await?;
    expect(reply, "session identity");

    assert!(
        optional_attachments_bucket(&host.jetstream)
            .await?
            .is_none(),
        "a rejected call must not even create the bucket"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn create_attachment_succeeds_when_activity_cannot_be_updated() -> Result<()> {
    let host = AttachmentHost::start().await?;
    let owner = session().owner();
    // The activity record is read before it is updated, so one that doesn't
    // parse makes the update fail.
    let sessions = host
        .jetstream
        .create_key_value(async_nats::jetstream::kv::Config {
            bucket: "harnx_sessions".to_string(),
            ..Default::default()
        })
        .await?;
    let key = format!("sessions/{owner}/activity");
    sessions.put(&key, "not json".into()).await?;
    let touched = harnx_blob_store::touch_activity(&host.jetstream, &owner).await;
    assert!(touched.is_err(), "the test must really break the update");

    let (url, _) = store(&host, "page.html", b"<p>").await?;
    let blob = harnx_blob_store::resolve(&host.jetstream, &url).await?;
    assert_eq!(blob.bytes, b"<p>");
    let bucket = optional_attachments_bucket(&host.jetstream)
        .await?
        .context("bucket")?;
    assert_eq!(session_attachment_summary(&bucket, &owner).await?.count, 1);
    assert_eq!(sessions.get(&key).await?.context("activity")?, "not json");
    Ok(())
}
