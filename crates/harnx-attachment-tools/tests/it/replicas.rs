//! `attachment_create` creates the attachments bucket with the connection's
//! replica count, and still opens an existing bucket that has fewer.

use super::{tool_session, AttachmentToolset};
use harnx_blob_store::media::ensure_attachments_bucket;
use harnx_toolset::{ToolInvocation, ToolInvocationContext, ToolInvokeError, Toolset};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

async fn create(toolset: &AttachmentToolset) -> Result<Value, ToolInvokeError> {
    toolset
        .invoke_with_context(ToolInvocation {
            tool: "attachment_create".to_string(),
            args: json!({ "content": "replicated", "mime_type": "text/plain" }),
            context: ToolInvocationContext {
                invoking_session: Some(tool_session()),
                ..ToolInvocationContext::default()
            },
            cancel: CancellationToken::new(),
        })
        .await
}

#[tokio::test]
async fn nats_create_uses_connection_replicas() {
    let Some(nats) = harnx_test_bins::spawn_nats_server()
        .await
        .expect("start nats-server")
    else {
        panic!("installed pinned nats-server required");
    };
    let client = async_nats::connect(nats.url())
        .await
        .expect("connect to test NATS server");
    let toolset = AttachmentToolset::with_client(client.clone(), 3);

    // One server can't create a bucket with three replicas, and the error
    // says why.
    match create(&toolset).await {
        Err(ToolInvokeError::Recoverable(message)) => assert!(
            message.contains("create NATS session attachment object store with 3 replicas")
                && message.contains("not supported in non-clustered mode"),
            "{message}"
        ),
        other => panic!("expected a recoverable error, got {other:?}"),
    }

    // An existing bucket with fewer replicas still opens.
    ensure_attachments_bucket(&async_nats::jetstream::new(client), 1)
        .await
        .expect("create a one-replica bucket");
    let created = create(&toolset).await.expect("create in existing bucket");
    assert_ne!(created["isError"], true, "{created}");
}
