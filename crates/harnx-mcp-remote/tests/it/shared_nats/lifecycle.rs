//! Plan tests 11–13: startup diagnostic precedence, in-process recovery
//! after upstream session loss (the failed call is never replayed), and the
//! R6 mode-conflict rejections. Also the shared-mode credential preflight,
//! which must run before any NATS lookup, and the safe, shared failure of a
//! reconnect or startup connect in a non-OAuth mode.

use std::process::Output;
use std::sync::atomic::Ordering;

use anyhow::{Context, Result};

use super::fixture::{
    first_text, ok, poll_until, recoverable, text_args, Broker, Launch, DEADLINE,
};
use super::upstream::MockUpstream;
use crate::common::proxy_binary_path;

/// Runs the binary to completion with a cleared environment plus `env`:
/// no broker, no scope, no stdio client.
async fn run_bare(args: &[&str], env: &[(&str, &str)]) -> Result<Output> {
    let binary = proxy_binary_path().context("harnx-mcp-remote binary not found")?;
    let output = tokio::process::Command::new(binary)
        .args(args)
        .env_clear()
        .envs(env.iter().copied())
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    Ok(tokio::time::timeout(DEADLINE, output)
        .await
        .context("harnx-mcp-remote did not exit")??)
}

fn failed_stderr(output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(!output.status.success(), "expected failure: {stderr}");
    stderr
}

/// Test 11 (scope): without HARNX_SERVER_SCOPE, and with the NATS URL also
/// unset, shared mode points the user at `--mcp-stdio`; scope is checked
/// before NATS.
#[tokio::test(flavor = "multi_thread")]
async fn missing_scope_without_nats_env_suggests_mcp_stdio() -> Result<()> {
    harnx_core::require_nextest();
    let output = run_bare(
        &["--url", "http://127.0.0.1:9/mcp", "--name", "handmade"],
        &[],
    )
    .await?;
    let stderr = failed_stderr(&output);
    assert!(stderr.contains("HARNX_SERVER_SCOPE"), "{stderr}");
    assert!(
        stderr.contains("run it standalone with --mcp-stdio"),
        "{stderr}"
    );
    assert!(!stderr.contains("HARNX_NATS_URL"), "{stderr}");
    Ok(())
}

/// Test 11 (name): without a name, shared mode says a tool-server name is
/// needed (or `--mcp-stdio`), not native mode's `<server>_connect` wording,
/// and before checking scope or NATS.
#[tokio::test(flavor = "multi_thread")]
async fn missing_name_prints_the_shared_mode_message() -> Result<()> {
    harnx_core::require_nextest();
    let output = run_bare(&["--url", "http://127.0.0.1:9/mcp"], &[]).await?;
    let stderr = failed_stderr(&output);
    assert!(
        stderr.contains("needs a tool server name: pass --name <name>"),
        "{stderr}"
    );
    assert!(stderr.contains("--mcp-stdio"), "{stderr}");
    assert!(!stderr.contains("_connect"), "{stderr}");
    assert!(!stderr.contains("HARNX_SERVER_SCOPE"), "{stderr}");
    Ok(())
}

/// The shared-mode credential preflight runs before the name, scope and
/// NATS checks: a plaintext bearer to a non-loopback host is refused with no
/// `--mcp-stdio`, no name and no NATS environment at all.
#[tokio::test(flavor = "multi_thread")]
async fn credential_policy_is_checked_before_nats() -> Result<()> {
    harnx_core::require_nextest();
    let output = run_bare(
        &[
            "--url",
            "http://example.invalid/mcp",
            "--bearer-token",
            "preflight-token-0c4d",
        ],
        &[],
    )
    .await?;
    let stderr = failed_stderr(&output);
    assert!(
        stderr.contains("refusing to send bearer token over non-HTTPS URL"),
        "{stderr}"
    );
    for later in ["HARNX_SERVER_SCOPE", "HARNX_NATS_URL", "tool server name"] {
        assert!(!stderr.contains(later), "{later} checked first: {stderr}");
    }
    assert!(!stderr.contains("preflight-token-0c4d"), "{stderr}");
    Ok(())
}

/// Test 12: an expired upstream session fails the call that saw it, with
/// exactly one tool POST (no replay), and the next call reconnects in the
/// same process and succeeds.
#[tokio::test(flavor = "multi_thread")]
async fn session_loss_fails_once_without_replay_then_reconnects() -> Result<()> {
    harnx_core::require_nextest();
    let Some(broker) = Broker::start().await? else {
        return Ok(());
    };
    let upstream = MockUpstream::spawn().await?;
    let state = &upstream.state;
    let (mut remote, _registration) = Launch::new("recovery", &["--url", &upstream.url])
        .start(&broker)
        .await?;
    let sessions_before = state.initialize_count.load(Ordering::SeqCst);

    ok(remote.call(&broker, "echo", text_args("before")).await?)?;
    assert_eq!(state.tool_posts.load(Ordering::SeqCst), 1);
    assert_eq!(
        state.initialize_count.load(Ordering::SeqCst),
        sessions_before,
        "the first call must use the session startup listed tools on"
    );

    state.expire_next_tool_post.store(true, Ordering::SeqCst);
    let error = recoverable(remote.call(&broker, "echo", text_args("lost")).await?)?;
    assert!(error.contains("session was lost"), "{error}");
    assert!(error.contains("not retried"), "{error}");
    assert_eq!(
        state.tool_posts.load(Ordering::SeqCst),
        2,
        "the failed call must not be replayed"
    );
    assert_eq!(
        state.initialize_count.load(Ordering::SeqCst),
        sessions_before,
        "rmcp must not re-initialize and resend on its own"
    );
    assert_eq!(state.executed.names(), vec!["echo"]);

    let result = ok(remote.call(&broker, "echo", text_args("after")).await?)?;
    assert!(first_text(&result).contains("after"));
    assert_eq!(state.tool_posts.load(Ordering::SeqCst), 3);
    assert_eq!(
        state.initialize_count.load(Ordering::SeqCst),
        sessions_before + 1
    );
    assert_eq!(state.executed.names(), vec!["echo", "echo"]);

    remote.shutdown().await?;
    upstream.shutdown().await;
    Ok(())
}

const RECONNECT_BEARER: &str = "reconnect-bearer-5e1a";

/// Debug line `SharedUpstream::lease` writes when a caller has to wait for
/// another call's session check or reconnect.
const WAITING_FOR_SESSION: &str = "waiting for another call's upstream session check or reconnect";

/// Warning `SharedUpstream::lease` writes once per failed reconnect attempt.
const RECONNECT_FAILED_LOG: &str =
    "reconnect to the remote MCP server failed (connect error); the next call tries again";

/// A reconnect that fails (the upstream's `initialize` echoes the bearer) is
/// reported without the bearer and logged once per attempt with fixed text,
/// and is shared: callers queued behind one failed attempt all get its error
/// instead of retrying it in turn. A later call tries afresh and recovers
/// once the upstream does.
///
/// The batch's attempt is held open at the upstream until the process has
/// logged that both other callers are waiting on it, so the assertion
/// doesn't depend on how quickly the requests arrive.
#[tokio::test(flavor = "multi_thread")]
async fn failed_reconnect_is_safe_and_shared_by_queued_callers() -> Result<()> {
    harnx_core::require_nextest();
    let Some(broker) = Broker::start().await? else {
        return Ok(());
    };
    let upstream = MockUpstream::spawn().await?;
    let state = &upstream.state;
    let (mut remote, _registration) = Launch::new(
        "reconnect",
        &["--url", &upstream.url, "--bearer-token", RECONNECT_BEARER],
    )
    .env("HARNX_LOG_LEVEL", "debug")
    .start(&broker)
    .await?;
    ok(remote.call(&broker, "echo", text_args("before")).await?)?;

    state.expire_next_tool_post.store(true, Ordering::SeqCst);
    recoverable(remote.call(&broker, "echo", text_args("lost")).await?)?;
    state.fail_initialize.store(true, Ordering::SeqCst);

    // One caller alone measures what a single connect attempt costs the
    // upstream in initialize requests.
    let before = state.initialize_count.load(Ordering::SeqCst);
    let error = recoverable(remote.call(&broker, "echo", text_args("alone")).await?)?;
    assert_reconnect_error_is_safe(&error);
    let per_attempt = state.initialize_count.load(Ordering::SeqCst) - before;
    assert!(per_attempt >= 1, "the lone caller must try to reconnect");

    // A fresh batch after that failure retries once, and all of it shares
    // the one outcome.
    //
    // The gate holds the batch's `initialize` only until the child's own
    // `CONNECT_TIMEOUT` (8s, `src/shared_nats/upstream.rs`) gives up on it,
    // not for the whole 30s `poll_until` deadline. Callers that haven't
    // queued by then see a "timed out" attempt and the warning counts below
    // fail with the stderr printed. Keep the queueing quick rather than
    // shortening the poll, which would only hide where it went wrong.
    state.initialize_gate.hold();
    let before = state.initialize_count.load(Ordering::SeqCst);
    let waits_before = remote.stderr.text().matches(WAITING_FOR_SESSION).count();
    let requests: Vec<_> = (0..3)
        .map(|n| remote.request("echo", text_args(&format!("queued {n}"))))
        .collect();
    let (replies, queued) = tokio::join!(
        futures::future::join_all(requests.iter().map(|request| remote.send(&broker, request))),
        async {
            let queued = poll_until(|| {
                state.initialize_count.load(Ordering::SeqCst) > before
                    && remote.stderr.text().matches(WAITING_FOR_SESSION).count() - waits_before >= 2
            })
            .await;
            state.initialize_gate.release();
            queued
        }
    );
    assert!(
        queued,
        "two callers never queued behind the held reconnect:\n{}",
        remote.stderr.text()
    );
    for reply in replies {
        assert_reconnect_error_is_safe(&recoverable(reply?)?);
    }
    assert_eq!(
        state.initialize_count.load(Ordering::SeqCst) - before,
        per_attempt,
        "queued callers must share one failed reconnect attempt"
    );

    state.fail_initialize.store(false, Ordering::SeqCst);
    let result = ok(remote.call(&broker, "echo", text_args("after")).await?)?;
    assert!(first_text(&result).contains("after"));

    let stderr = remote.shutdown().await?;
    assert_eq!(
        stderr.matches(RECONNECT_FAILED_LOG).count(),
        2,
        "one warning per failed attempt (the lone caller's and the batch's):\n{stderr}"
    );
    assert_eq!(stderr.matches("session was lost").count(), 1, "{stderr}");
    assert!(!stderr.contains(RECONNECT_BEARER), "{stderr}");
    upstream.shutdown().await;
    Ok(())
}

fn assert_reconnect_error_is_safe(error: &str) {
    assert!(
        error.contains("reconnect to the remote MCP server failed"),
        "{error}"
    );
    assert!(!error.contains(RECONNECT_BEARER), "{error}");
}

/// A non-OAuth startup connect that fails (the upstream's `initialize`
/// echoes the bearer) is retried without registering, and no retry warning
/// carries the bearer. The redaction itself is unit-tested in
/// `shared_nats::toolset`: rmcp drops the upstream's text from this
/// particular connect error.
#[tokio::test(flavor = "multi_thread")]
async fn startup_failure_does_not_leak_the_configured_bearer() -> Result<()> {
    harnx_core::require_nextest();
    let Some(broker) = Broker::start().await? else {
        return Ok(());
    };
    let upstream = MockUpstream::spawn().await?;
    upstream.state.fail_initialize.store(true, Ordering::SeqCst);
    let bearer = "startup-bearer-77d0";
    let mut remote = Launch::new(
        "startup-redaction",
        &["--url", &upstream.url, "--bearer-token", bearer],
    )
    .spawn(&broker)?;
    remote
        .wait_for_stderr("remote MCP startup attempt", 2, DEADLINE)
        .await?;
    assert!(
        broker.registry_keys().await?.is_empty(),
        "nothing may be registered"
    );
    let stderr = remote.shutdown().await?;
    assert!(
        upstream.state.initialize_count.load(Ordering::SeqCst) >= 2,
        "startup must have retried the failing initialize: {stderr}"
    );
    assert!(stderr.contains("start shared NATS mode"), "{stderr}");
    assert!(!stderr.contains(bearer), "{stderr}");
    upstream.shutdown().await;
    Ok(())
}

/// A malformed NATS environment is a configuration error, not an outage:
/// it still exits at once instead of entering the startup retries.
#[tokio::test(flavor = "multi_thread")]
async fn invalid_nats_environment_exits_without_retrying() -> Result<()> {
    harnx_core::require_nextest();
    let scope = harnx_core::instance::ServerScope::new();
    let output = run_bare(
        &["--url", "http://127.0.0.1:9/mcp", "--name", "bad-env"],
        &[
            ("HARNX_SERVER_SCOPE", scope.as_str()),
            ("HARNX_NATS_URL", "nats://127.0.0.1:9"),
            ("HARNX_NATS_REPLICAS", "bogus"),
        ],
    )
    .await?;
    let stderr = failed_stderr(&output);
    assert!(stderr.contains("HARNX_NATS_REPLICAS"), "{stderr}");
    assert!(!stderr.contains("attempt 1 failed"), "{stderr}");
    Ok(())
}

fn assert_usage_error(output: &Output, flags: &[&str]) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(2),
        "usage error expected: {stderr}"
    );
    assert!(stderr.contains("cannot be used with"), "{stderr}");
    for flag in flags {
        assert!(stderr.contains(flag), "{flag} not named: {stderr}");
    }
}

/// Test 13: R6 combinations are usage errors, and native mode still rejects
/// a process-wide bearer token.
#[tokio::test(flavor = "multi_thread")]
async fn mode_conflicts_and_native_bearer_are_rejected() -> Result<()> {
    harnx_core::require_nextest();
    let dir = tempfile::tempdir()?;
    let key = dir.path().join("credentials.key");
    std::fs::write(&key, [7u8; 32])?;
    let key = key.display().to_string();
    let url = "https://example.invalid/mcp";

    let native_stdio = run_bare(
        &["--url", url, "--credentials-key-file", &key, "--mcp-stdio"],
        &[],
    )
    .await?;
    assert_usage_error(&native_stdio, &["--credentials-key-file", "--mcp-stdio"]);

    let filter_stdio =
        run_bare(&["--url", url, "--enable-tool", "echo", "--mcp-stdio"], &[]).await?;
    assert_usage_error(&filter_stdio, &["--enable-tool", "--mcp-stdio"]);

    let filter_native = run_bare(
        &[
            "--url",
            url,
            "--enable-tool",
            "echo",
            "--credentials-key-file",
            &key,
        ],
        &[],
    )
    .await?;
    assert_usage_error(&filter_native, &["--enable-tool", "--credentials-key-file"]);

    let native_bearer = run_bare(
        &[
            "--url",
            url,
            "--credentials-key-file",
            &key,
            "--name",
            "native",
            "--bearer-token",
            "native-bearer-ab12",
        ],
        &[],
    )
    .await?;
    let stderr = failed_stderr(&native_bearer);
    assert!(
        stderr.contains("native mode does not accept --bearer-token"),
        "{stderr}"
    );
    assert!(!stderr.contains("native-bearer-ab12"), "{stderr}");
    Ok(())
}
