//! Replies the gateway must refuse. Each one leaves the session unchanged.
use super::*;
use crate::policy::FailureKind;

/// Base64 of one byte more than a file may hold, at the encoded length of a
/// file that is exactly at the limit, so only the decoded check can catch it.
fn one_byte_over_at_the_same_encoded_length() -> String {
    let encoded = STANDARD.encode(vec![0; WRITE_MAX_BYTES + 1]);
    assert_eq!(encoded.len(), WRITE_MAX_BYTES.div_ceil(3) * 4);
    encoded
}

#[tokio::test(flavor = "multi_thread")]
async fn nats_unusable_pod_replies_are_recoverable_and_store_nothing() -> Result<()> {
    let fixture = start().await?;
    let fields = |fields: Value| json!({"content": [], "structuredContent": fields});
    for (reply, expected) in [
        (json!(null), "no structured content"),
        (json!({}), "no structured content"),
        (
            json!({"content": [{"type": "text", "text": "AA=="}]}),
            "no structured content",
        ),
        (fields(json!("AA==")), "no structured content"),
        (fields(json!({})), "no data_base64"),
        (fields(json!({"data_base64": null})), "not a string"),
        (fields(json!({"data_base64": "private!"})), "Invalid base64"),
        (
            fields(json!({"data_base64": one_byte_over_at_the_same_encoded_length()})),
            "Decoded content too large",
        ),
    ] {
        fixture.reply(Ok(reply));
        let message = recoverable_message(fixture.create(json!({"path": "/workspace/a"})).await);
        assert!(message.contains("unusable read_bytes reply"), "{message}");
        assert!(message.contains("nothing was stored"), "{message}");
        assert!(message.contains(expected), "{message}");
        assert!(!message.contains("private!"), "{message}");
    }
    assert_eq!(fixture.stored_files(SESSION).await?, 0);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn nats_pod_error_replies_reach_the_agent_bounded() -> Result<()> {
    let fixture = start().await?;
    let error = |content: Value| json!({"isError": true, "content": content});
    // An error wins over a payload in the same reply.
    let mut with_payload = error(json!([{"type": "text", "text": "disk error"}]));
    with_payload["structuredContent"] = json!({"data_base64": "AA=="});
    for (reply, expected) in [
        (with_payload, "disk error".to_string()),
        (
            error(json!([])),
            "the sandbox fs server failed to read the file without saying why".to_string(),
        ),
        (
            error(json!([{"type": "text", "text": "é".repeat(1_000_000)}])),
            "é".repeat(2000),
        ),
    ] {
        fixture.reply(Ok(reply));
        let message = recoverable_message(fixture.create(json!({"path": "/workspace/a"})).await);
        assert_eq!(message, expected);
    }
    assert_eq!(fixture.stored_files(SESSION).await?, 0);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn nats_rejected_mime_types_store_nothing() -> Result<()> {
    let fixture = start().await?;
    for (mime_type, expected) in [("text/plain", "not valid UTF-8"), ("nonsense", "nonsense")] {
        fixture.reply(Ok(read_reply(b"\xff\xfe\0")));
        let args = json!({"path": "/workspace/a", "mime_type": mime_type});
        let message = recoverable_message(fixture.create(args).await);
        assert!(message.contains(expected), "{message}");
    }
    assert_eq!(fixture.stored_files(SESSION).await?, 0);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn nats_transport_failures_are_recoverable_and_not_retried() -> Result<()> {
    let fixture = start().await?;
    let failure = McpCallError::call(FailureKind::Transport, "response", 1, "reset by peer");
    fixture.reply(Err(failure));
    let message = recoverable_message(fixture.create(json!({"path": "/workspace/a"})).await);
    assert_eq!(message, "reset by peer");

    let mut closed = McpCallError::call(FailureKind::Transport, "response", 1, "transport closed");
    closed.kind = McpCallErrorKind::TransportClosed;
    fixture.reply(Err(closed));
    let message = recoverable_message(fixture.create(json!({"path": "/workspace/a"})).await);
    assert!(message.contains("nothing was stored"), "{message}");
    assert_eq!(fixture.caller.calls.lock().len(), 2);
    assert_eq!(fixture.stored_files(SESSION).await?, 0);
    Ok(())
}
