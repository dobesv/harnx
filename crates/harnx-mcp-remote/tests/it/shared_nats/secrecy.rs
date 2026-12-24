//! Plan tests 6–10b: credential redaction in bearer/header mode, and the
//! client-credentials secrecy rules (sanitized errors, refresh after 401,
//! safe startup failures, OTLP exclusions and the forced stderr filter)
//! carried over to NATS mode.

use std::sync::atomic::Ordering;

use anyhow::Result;

use super::fixture::{first_text, ok, recoverable, text_args, Broker, Launch, DEADLINE};
use super::scenario::OauthRun;
use super::upstream::MockUpstream;
use crate::client_credentials::fixture::{
    oauth_args, write_client_secret_file, ClientCredentialsUpstream, TokenMode, CLIENT_SECRET,
    INIT_DATA_SENTINEL, INIT_MSG_SENTINEL, SAFE_UPSTREAM_FAILURE, TOKEN_PREFIX,
    UPSTREAM_META_SENTINEL,
};
use crate::client_credentials::telemetry::{
    assert_exported_spans_are_safe, traced_command, TraceCollector,
};

const BEARER: &str = "redact-bearer-3e7a1f";
const HEADER_SECRET: &str = "redact-header-key-b92c";

fn assert_absent(surface: &str, text: &str, secrets: &[&str]) {
    for secret in secrets {
        assert!(
            !text.contains(secret),
            "{surface} leaked {secret:?}: {text}"
        );
    }
}

/// The startup line names the upstream origin only: a key carried in the
/// `--url` query string or userinfo never reaches stderr.
#[tokio::test(flavor = "multi_thread")]
async fn startup_log_names_only_the_upstream_origin() -> Result<()> {
    harnx_core::require_nextest();
    const QUERY_SECRET: &str = "shared-query-token-71c4";
    const USERINFO_SECRET: &str = "shared-userinfo-pw-2b8d";
    let Some(broker) = Broker::start().await? else {
        return Ok(());
    };
    let upstream = MockUpstream::spawn().await?;
    let origin = upstream
        .url
        .strip_suffix("/mcp")
        .expect("mock upstream serves /mcp")
        .to_owned();
    let host = origin.trim_start_matches("http://");
    let url = format!("http://user:{USERINFO_SECRET}@{host}/mcp?access_token={QUERY_SECRET}");
    let (remote, _registration) = Launch::new("startup-log", &["--url", &url])
        .start(&broker)
        .await?;
    let stderr = remote.shutdown().await?;
    assert!(
        stderr.contains(&format!("starting shared NATS mode for {origin}")),
        "{stderr}"
    );
    assert_absent("stderr", &stderr, &[QUERY_SECRET, USERINFO_SECRET]);
    upstream.shutdown().await;
    Ok(())
}

/// Test 6: the bearer token and a `--header` value echoed back by the
/// upstream, in a result or in a JSON-RPC error, are redacted.
#[tokio::test(flavor = "multi_thread")]
async fn echoed_bearer_and_header_values_are_redacted() -> Result<()> {
    harnx_core::require_nextest();
    let Some(broker) = Broker::start().await? else {
        return Ok(());
    };
    let upstream = MockUpstream::spawn().await?;
    let header = format!("X-Api-Key: {HEADER_SECRET}");
    let (mut remote, _registration) = Launch::new(
        "redact",
        &[
            "--url",
            &upstream.url,
            "--bearer-token",
            BEARER,
            "--header",
            &header,
        ],
    )
    .start(&broker)
    .await?;

    let result = ok(remote.call(&broker, "echo", text_args("visible")).await?)?;
    let text = serde_json::to_string(&result)?;
    assert!(text.contains("visible"), "{text}");
    assert_absent("echoed result", &text, &[BEARER, HEADER_SECRET]);

    let error = recoverable(remote.call(&broker, "leak", text_args("x")).await?)?;
    assert!(error.contains("upstream saw headers"), "{error}");
    assert_absent("upstream error", &error, &[BEARER, HEADER_SECRET]);

    // The upstream really did receive both values.
    assert_eq!(
        upstream.state.last_call_header("x-api-key").as_deref(),
        Some(HEADER_SECRET)
    );
    assert_eq!(
        upstream.state.last_call_header("authorization"),
        Some(format!("Bearer {BEARER}"))
    );

    let stderr = remote.shutdown().await?;
    assert_absent("stderr", &stderr, &[BEARER, HEADER_SECRET]);
    upstream.shutdown().await;
    Ok(())
}

/// Test 7: in client-credentials mode a JSON-RPC error becomes
/// `SAFE_UPSTREAM_FAILURE`, and an `is_error` result keeps its failure flag
/// and envelope with the content replaced.
#[tokio::test(flavor = "multi_thread")]
async fn client_credentials_errors_are_sanitized() -> Result<()> {
    harnx_core::require_nextest();
    let Some(OauthRun {
        broker,
        upstream,
        mut remote,
        ..
    }) = OauthRun::start("oauth-errors").await?
    else {
        return Ok(());
    };

    let error = recoverable(remote.call(&broker, "fail_jsonrpc", text_args("x")).await?)?;
    assert_eq!(error, SAFE_UPSTREAM_FAILURE);

    let result = ok(remote
        .call(&broker, "fail_is_error", text_args("x"))
        .await?)?;
    assert_eq!(result["isError"], true);
    assert_eq!(
        result["content"],
        serde_json::json!([{ "type": "text", "text": SAFE_UPSTREAM_FAILURE }])
    );
    let text = serde_json::to_string(&result)?;
    assert_absent(
        "is_error result",
        &text,
        &[TOKEN_PREFIX, "tool failed after", UPSTREAM_META_SENTINEL],
    );
    assert!(
        result.get("_meta").is_none(),
        "upstream _meta must not reach the caller: {text}"
    );

    let stderr = remote.shutdown().await?;
    assert_absent(
        "stderr",
        &stderr,
        &[TOKEN_PREFIX, CLIENT_SECRET, "saw bearer"],
    );
    upstream.shutdown().await;
    Ok(())
}

/// Test 8: a 401 on a NATS-dispatched call refreshes the token and retries
/// once, and the call succeeds.
#[tokio::test(flavor = "multi_thread")]
async fn client_credentials_refreshes_after_a_401() -> Result<()> {
    harnx_core::require_nextest();
    let Some(OauthRun {
        broker,
        upstream,
        mut remote,
        ..
    }) = OauthRun::start("oauth-refresh").await?
    else {
        return Ok(());
    };

    ok(remote.call(&broker, "echo", text_args("first")).await?)?;
    assert_eq!(upstream.state.token_exchanges.load(Ordering::SeqCst), 1);
    upstream.state.reject_token(&format!("{TOKEN_PREFIX}1"));

    let result = ok(remote.call(&broker, "echo", text_args("second")).await?)?;
    assert!(first_text(&result).contains("second"));
    assert_eq!(upstream.state.token_exchanges.load(Ordering::SeqCst), 2);
    assert_eq!(upstream.state.unauthorized_401s.load(Ordering::SeqCst), 1);
    assert_eq!(
        upstream.state.last_authorization.lock().unwrap().clone(),
        Some(format!("Bearer {TOKEN_PREFIX}2"))
    );

    remote.shutdown().await?;
    upstream.shutdown().await;
    Ok(())
}

async fn assert_startup_failure_is_safe(upstream: ClientCredentialsUpstream) -> Result<()> {
    let Some(broker) = Broker::start().await? else {
        return Ok(());
    };
    let (_dir, secret) = write_client_secret_file();
    let mut remote = Launch::new("oauth-startup", &oauth_args(&upstream, &secret, &[]))
        .env("HARNX_LOG_LEVEL", "trace")
        .env("HARNX_LOG_FILTER", "trace")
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
        stderr.contains("could not connect to the remote MCP server in client-credentials mode"),
        "{stderr}"
    );
    let host = upstream
        .mcp_url
        .trim_start_matches("http://")
        .trim_end_matches("/mcp")
        .to_owned();
    assert_absent(
        "startup stderr",
        &stderr,
        &[
            &upstream.mcp_url,
            &upstream.token_url,
            &host,
            CLIENT_SECRET,
            TOKEN_PREFIX,
            "provider prose",
            INIT_MSG_SENTINEL,
            INIT_DATA_SENTINEL,
        ],
    );
    upstream.shutdown().await;
    Ok(())
}

/// Test 9 (token exchange): a failing token endpoint keeps startup retrying
/// before registration, each attempt logging a static diagnostic.
#[tokio::test(flavor = "multi_thread")]
async fn startup_token_failure_retries_without_registering_or_leaking() -> Result<()> {
    harnx_core::require_nextest();
    let upstream = ClientCredentialsUpstream::spawn_mode(
        TokenMode::Error {
            status: 400,
            code: "invalid_client",
        },
        3600,
    )
    .await;
    assert_startup_failure_is_safe(upstream).await
}

/// Test 9 (handshake): an upstream whose `initialize` fails (echoing the
/// presented token) is retried the same way.
#[tokio::test(flavor = "multi_thread")]
async fn startup_handshake_failure_retries_without_registering_or_leaking() -> Result<()> {
    harnx_core::require_nextest();
    let upstream = ClientCredentialsUpstream::spawn().await;
    upstream.state.fail_initialize.store(true, Ordering::SeqCst);
    assert_startup_failure_is_safe(upstream).await
}

/// Test 10: OTLP export in client-credentials NATS mode carries the safe
/// startup span (positive control) and no `rmcp`/`reqwest`/`hyper` spans,
/// even under trace-level `RUST_LOG`.
#[tokio::test(flavor = "multi_thread")]
async fn client_credentials_otlp_exports_only_safe_spans() -> Result<()> {
    harnx_core::require_nextest();
    let Some(broker) = Broker::start().await? else {
        return Ok(());
    };
    let upstream = ClientCredentialsUpstream::spawn().await;
    let (_dir, secret) = write_client_secret_file();
    let collector = TraceCollector::start().await?;
    let launch = Launch::new("oauth-otlp", &oauth_args(&upstream, &secret, &[]));
    let mut command = traced_command(launch.args(), &collector.endpoint)?;
    command
        .env("HARNX_NATS_URL", &broker.url)
        .env("HARNX_SERVER_SCOPE", launch.scope.as_str());
    let mut remote = launch.spawn_command(command)?;
    remote.registration(&broker).await?;

    ok(remote.call(&broker, "echo", text_args("otlp")).await?)?;
    let error = recoverable(remote.call(&broker, "fail_jsonrpc", text_args("x")).await?)?;
    assert_eq!(error, SAFE_UPSTREAM_FAILURE);

    let stderr = tokio::time::timeout(DEADLINE, remote.shutdown()).await??;
    assert!(
        stderr.contains("starting in client-credentials mode"),
        "{stderr}"
    );
    upstream.shutdown().await;
    let exports = collector.drain().await?;
    assert_exported_spans_are_safe(&exports);
    let exported = format!("{exports:?}");
    assert_absent(
        "OTLP export",
        &exported,
        &[CLIENT_SECRET, TOKEN_PREFIX, "saw bearer"],
    );
    Ok(())
}

/// Test 10b: a permissive `HARNX_LOG_FILTER` can't widen the forced stderr
/// filter: an upstream payload sentinel never reaches stderr, while the
/// app's own safe startup and registration lines do.
#[tokio::test(flavor = "multi_thread")]
async fn client_credentials_stderr_filter_is_forced() -> Result<()> {
    harnx_core::require_nextest();
    const SENTINEL: &str = "payload-sentinel-6d1f0a";
    let Some(broker) = Broker::start().await? else {
        return Ok(());
    };
    let upstream = ClientCredentialsUpstream::spawn().await;
    let (_dir, secret) = write_client_secret_file();
    let (mut remote, _registration) =
        Launch::new("oauth-stderr", &oauth_args(&upstream, &secret, &[]))
            .env("HARNX_LOG_LEVEL", "trace")
            .env("HARNX_LOG_FILTER", "trace")
            .env("RUST_LOG", "trace")
            .start(&broker)
            .await?;

    let result = ok(remote.call(&broker, "echo", text_args(SENTINEL)).await?)?;
    assert!(
        first_text(&result).contains(SENTINEL),
        "sentinel must travel"
    );

    let stderr = remote.shutdown().await?;
    assert!(
        stderr.contains("starting in client-credentials mode"),
        "{stderr}"
    );
    assert!(
        stderr.contains("registering") && stderr.contains("upstream tool(s) on NATS"),
        "{stderr}"
    );
    assert_absent(
        "drained stderr",
        &stderr,
        &[
            SENTINEL,
            CLIENT_SECRET,
            TOKEN_PREFIX,
            &upstream.mcp_url,
            &upstream.token_url,
        ],
    );
    upstream.shutdown().await;
    Ok(())
}
