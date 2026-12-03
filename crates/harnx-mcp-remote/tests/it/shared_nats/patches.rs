//! The `--tools-list-patch`, `--tool-call-patch` and `--tool-result-patch`
//! flags apply in shared NATS mode the same way they do in the stdio proxy
//! and native mode.

use std::sync::atomic::Ordering;

use anyhow::Result;

use super::fixture::{first_text, ok, recoverable, text_args, tool_names, Broker, Launch};
use super::scenario::PlainRun;
use super::upstream::MockUpstream;

/// Upstream-sourced text a failing patch must not quote back.
const SENTINEL: &str = "patch-sentinel-5d1e";

/// The list patch shapes the registration, the call patch rewrites the
/// arguments the upstream sees, and the result patch rewrites the reply.
#[tokio::test(flavor = "multi_thread")]
async fn patches_shape_the_catalog_calls_and_results() -> Result<()> {
    harnx_core::require_nextest();
    let Some(PlainRun {
        broker,
        upstream,
        mut remote,
        registration,
    }) = PlainRun::start_with(
        "patched",
        &[
            "--tools-list-patch",
            r#".tools |= map(select(.name != "admin_delete"))"#,
            "--tool-call-patch",
            r#".arguments.text = ("patched:" + .arguments.text)"#,
            "--tool-result-patch",
            r#".content += [{"type": "text", "text": "result-patched"}]"#,
        ],
    )
    .await?
    else {
        return Ok(());
    };
    assert_eq!(tool_names(&registration), vec!["big", "echo", "leak"]);

    let result = ok(remote.call(&broker, "echo", text_args("hi")).await?)?;
    let echoed: serde_json::Value = serde_json::from_str(first_text(&result))?;
    assert_eq!(echoed["text"], "patched:hi", "{result}");
    assert_eq!(result["content"][1]["text"], "result-patched", "{result}");

    remote.shutdown().await?;
    upstream.shutdown().await;
    Ok(())
}

/// A failing call patch stops the call before the upstream, a failing
/// result patch fails the call; neither quotes message content.
#[tokio::test(flavor = "multi_thread")]
async fn patch_failures_are_sanitized() -> Result<()> {
    harnx_core::require_nextest();
    let Some(PlainRun {
        broker,
        upstream,
        mut remote,
        ..
    }) = PlainRun::start_with(
        "patch-failures",
        &[
            "--tool-call-patch",
            r#"if .name == "echo" then . else error(.arguments.text) end"#,
            "--tool-result-patch",
            "error(.content[0].text)",
        ],
    )
    .await?
    else {
        return Ok(());
    };

    let call = recoverable(remote.call(&broker, "big", text_args(SENTINEL)).await?)?;
    assert!(call.contains("tool call not sent"), "{call}");
    assert!(call.contains("--tool-call-patch"), "{call}");
    assert!(!call.contains(SENTINEL), "{call}");
    assert!(upstream.state.executed.names().is_empty());

    let result = recoverable(remote.call(&broker, "echo", text_args(SENTINEL)).await?)?;
    assert!(result.contains("upstream tool result rejected"), "{result}");
    assert!(result.contains("--tool-result-patch"), "{result}");
    assert!(!result.contains(SENTINEL), "{result}");
    assert_eq!(upstream.state.executed.names(), vec!["echo"]);

    let stderr = remote.shutdown().await?;
    assert!(stderr.contains("tool call not sent"), "{stderr}");
    assert!(!stderr.contains(SENTINEL), "{stderr}");
    upstream.shutdown().await;
    Ok(())
}

/// An invalid expression exits non-zero before the upstream is contacted,
/// and the diagnostic names the flag without echoing the expression.
#[tokio::test(flavor = "multi_thread")]
async fn invalid_patch_expression_exits_before_connecting() -> Result<()> {
    harnx_core::require_nextest();
    let Some(broker) = Broker::start().await? else {
        return Ok(());
    };
    let upstream = MockUpstream::spawn().await?;
    let remote = Launch::new(
        "bad-patch",
        &["--url", &upstream.url, "--tool-call-patch", "nope(("],
    )
    .spawn(&broker)?;
    let (status, stderr) = remote.exit().await?;
    assert!(!status.success(), "invalid expression must fail: {stderr}");
    assert!(stderr.contains("--tool-call-patch"), "{stderr}");
    assert!(!stderr.contains("nope(("), "{stderr}");
    assert_eq!(upstream.state.initialize_count.load(Ordering::SeqCst), 0);
    upstream.shutdown().await;
    Ok(())
}
