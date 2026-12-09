//! Plan tests 3, 4 and 5: `--enable-tool` filtering with admission
//! rejection, `instructions_template` forwarding, and result-size limiting
//! with attachment overflow.

use anyhow::{Context, Result};
use serde_json::json;

use super::fixture::{first_text, ok, recoverable, text_args, tool_names, Broker, Launch};
use super::scenario::PlainRun;
use super::upstream::{MockUpstream, INSTRUCTIONS_TEMPLATE};

/// The original a bounded reply's `cid:media:` URL names, checking its MIME.
async fn retained<'t>(broker: &Broker, text: &'t str, mime: &str) -> Result<(&'t str, Vec<u8>)> {
    let url = text
        .split_whitespace()
        .find(|word| word.starts_with("cid:media:"))
        .context("attachment reference in bounded reply")?
        .trim_end_matches(['.', ',', ')']);
    let (bytes, stored_mime) = broker.attachment(url).await?;
    assert_eq!(stored_mime, mime);
    Ok((url, bytes))
}

/// Test 3: filtered tools are absent from the registration, and a direct
/// NATS request for one is rejected without reaching the upstream.
#[tokio::test(flavor = "multi_thread")]
async fn enable_tool_filters_the_registration_and_rejects_calls() -> Result<()> {
    harnx_core::require_nextest();
    let Some(PlainRun {
        broker,
        upstream,
        mut remote,
        registration,
    }) = PlainRun::start_with(
        "filtered",
        &["--enable-tool", "ech*", "--enable-tool", "big"],
    )
    .await?
    else {
        return Ok(());
    };
    assert_eq!(tool_names(&registration), vec!["big", "echo"]);

    let rejected = recoverable(remote.call(&broker, "admin_delete", text_args("x")).await?)?;
    assert!(
        rejected.contains("'admin_delete' is not available"),
        "{rejected}"
    );
    ok(remote.call(&broker, "echo", text_args("allowed")).await?)?;
    assert_eq!(upstream.state.executed.names(), vec!["echo"]);

    remote.shutdown().await?;
    upstream.shutdown().await;
    Ok(())
}

/// Test 4: the upstream's `instructions_template` is published, with and
/// without filtering.
#[tokio::test(flavor = "multi_thread")]
async fn instructions_template_is_forwarded_with_and_without_filtering() -> Result<()> {
    harnx_core::require_nextest();
    let Some(broker) = Broker::start().await? else {
        return Ok(());
    };
    let upstream = MockUpstream::spawn().await?;

    let (remote, registration) = Launch::new("unfiltered", &["--url", &upstream.url])
        .start(&broker)
        .await?;
    assert_eq!(
        registration.instructions_template.as_deref(),
        Some(INSTRUCTIONS_TEMPLATE)
    );
    remote.shutdown().await?;

    let (remote, registration) = Launch::new(
        "filtered",
        &["--url", &upstream.url, "--enable-tool", "echo"],
    )
    .start(&broker)
    .await?;
    assert_eq!(tool_names(&registration), vec!["echo"]);
    assert_eq!(
        registration.instructions_template.as_deref(),
        Some(INSTRUCTIONS_TEMPLATE)
    );
    remote.shutdown().await?;

    upstream.shutdown().await;
    Ok(())
}

const OVERSIZED: usize = harnx_toolset_server::result_limits::DEFAULT_MAX_RESULT_BYTES + 4096;

/// Test 5 (trusted session): an oversized result comes back bounded, with
/// a reference to the original stored for the invoking session.
#[tokio::test(flavor = "multi_thread")]
async fn oversized_result_with_a_trusted_session_is_bounded_and_retained() -> Result<()> {
    harnx_core::require_nextest();
    let Some(PlainRun {
        broker,
        upstream,
        mut remote,
        ..
    }) = PlainRun::start("limits").await?
    else {
        return Ok(());
    };

    let mut request = remote.request("big", json!({ "bytes": OVERSIZED }));
    request.parent_session_id = Some("limits-parent-session".into());
    request.parent_agent = Some("pantheon/tester".into());
    request.parent_local_session_id = Some("local-session-1".into());
    let result = ok(remote.send(&broker, &request).await?)?;

    let serialized = serde_json::to_vec(&result)?;
    assert!(
        serialized.len() <= harnx_toolset_server::result_limits::DEFAULT_MAX_RESULT_BYTES,
        "bounded reply was {} bytes",
        serialized.len()
    );
    let text = first_text(&result);
    let (_, bytes) = retained(&broker, text, "text/plain").await?;
    assert_eq!(bytes, "x".repeat(OVERSIZED).into_bytes());

    remote.shutdown().await?;
    upstream.shutdown().await;
    Ok(())
}

/// Test 5 (no trusted session): the reply is bounded, still a success, says
/// the original was not retained, and nothing is retained.
#[tokio::test(flavor = "multi_thread")]
async fn oversized_result_without_a_session_is_bounded_and_not_retained() -> Result<()> {
    harnx_core::require_nextest();
    let Some(PlainRun {
        broker,
        upstream,
        mut remote,
        ..
    }) = PlainRun::start("limits").await?
    else {
        return Ok(());
    };

    let result = ok(remote
        .call(&broker, "big", json!({ "bytes": OVERSIZED }))
        .await?)?;
    assert_ne!(result["isError"], true, "{result}");
    let text = first_text(&result);
    assert!(text.contains("original not retained"), "{text}");
    assert!(!text.contains("cid:media:"), "{text}");
    assert!(
        serde_json::to_vec(&result)?.len()
            <= harnx_toolset_server::result_limits::DEFAULT_MAX_RESULT_BYTES
    );
    let attachments = async_nats::jetstream::new(broker.client.clone())
        .get_object_store(harnx_blob_store::ATTACHMENTS_BUCKET)
        .await;
    if let Ok(store) = attachments {
        use futures::StreamExt;
        let mut objects = store.list().await?;
        assert!(objects.next().await.is_none(), "an original was retained");
    }

    remote.shutdown().await?;
    upstream.shutdown().await;
    Ok(())
}

/// End to end through the shared-NATS invocation path: an oversized JSON
/// result comes back as a structural outline naming a retained `cid:` that
/// the real `attachment_read` handler reads. The 65536-byte default would pass
/// this ~16 KiB result unchanged, so the first matching
/// `--tool-result-policy` must be wired for it to be bounded at all, and the
/// outline rows need `structured-preview`.
#[tokio::test(flavor = "multi_thread")]
async fn oversized_json_is_outlined_with_a_readable_cid_under_a_tool_policy() -> Result<()> {
    use harnx_attachment_tools::{handlers::attachment_read, ResultStyle};
    harnx_core::require_nextest();
    let Some(PlainRun {
        broker,
        upstream,
        mut remote,
        ..
    }) = PlainRun::start_with(
        "policy",
        &[
            "--max-result-bytes",
            "65536",
            "--tool-result-policy",
            "bi*=max_bytes:4096",
            "--tool-result-policy",
            "big=max_bytes:65536",
        ],
    )
    .await?
    else {
        return Ok(());
    };

    let mut request = remote.request("big", json!({ "bytes": 0, "json_items": 300 }));
    request.parent_session_id = Some("policy-parent-session".into());
    request.parent_agent = Some("pantheon/tester".into());
    request.parent_local_session_id = Some("local-session-1".into());
    let result = ok(remote.send(&broker, &request).await?)?;

    assert!(serde_json::to_vec(&result)?.len() <= 4096, "{result}");
    assert_ne!(result["isError"], true, "{result}");
    let text = first_text(&result);
    assert!(text.contains("\"items\": array[300]"), "{text}");
    let (url, bytes) = retained(&broker, text, "application/json").await?;
    assert_eq!(bytes, super::upstream::big_json(300).into_bytes());
    let read = attachment_read(
        &async_nats::jetstream::new(broker.client.clone()),
        serde_json::from_value(json!({ "url": url, "select": "/items/3" }))?,
        ResultStyle::Script,
    )
    .await?;
    let read = serde_json::to_value(read)?;
    assert_ne!(read["isError"], true, "{read}");
    let selected = read["structuredContent"]["text"]
        .as_str()
        .unwrap_or_default();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(selected)?,
        json!({ "id": 3, "name": "item 3" })
    );

    remote.shutdown().await?;
    upstream.shutdown().await;
    Ok(())
}
