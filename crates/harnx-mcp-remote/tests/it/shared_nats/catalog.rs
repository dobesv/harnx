//! Plan tests 3, 4 and 5: `--enable-tool` filtering with admission
//! rejection, `instructions_template` forwarding, and result-size limiting
//! with attachment overflow.

use anyhow::{Context, Result};
use serde_json::json;

use super::fixture::{first_text, ok, recoverable, text_args, tool_names, Broker, Launch};
use super::scenario::PlainRun;
use super::upstream::{MockUpstream, INSTRUCTIONS_TEMPLATE};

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
    let url = text
        .split_whitespace()
        .find(|word| word.starts_with("cid:media:"))
        .context("attachment reference in bounded reply")?
        .trim_end_matches(['.', ',', ')']);
    let (bytes, mime) = broker.attachment(url).await?;
    assert_eq!(mime, "text/plain");
    assert_eq!(bytes, "x".repeat(OVERSIZED).into_bytes());

    remote.shutdown().await?;
    upstream.shutdown().await;
    Ok(())
}

/// Test 5 (no trusted session): the reply is a bounded error and nothing is
/// retained.
#[tokio::test(flavor = "multi_thread")]
async fn oversized_result_without_a_session_is_a_bounded_error() -> Result<()> {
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
    assert_eq!(result["isError"], true);
    let text = first_text(&result);
    assert!(text.contains("original was not retained"), "{text}");
    assert!(!text.contains("cid:media:"), "{text}");
    assert!(serde_json::to_vec(&result)?.len() < 4096);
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
