//! Plan tests 1 and 2: every non-native auth mode registers on NATS by
//! default and completes a call with the expected credential, and a
//! worker-shaped launch carries the worker's package/config identity.

use std::sync::atomic::Ordering;

use anyhow::Result;

use super::fixture::{ok, text_args, tool_names, Broker, Launch};
use super::scenario::{OauthRun, PlainRun};
use super::upstream::{MockUpstream, UPSTREAM_TOOLS};
use crate::client_credentials::fixture::{ClientCredentialsUpstream, TokenMode, TOKEN_PREFIX};

fn sorted(names: &[&str]) -> Vec<String> {
    let mut names: Vec<String> = names.iter().map(|name| name.to_string()).collect();
    names.sort();
    names
}

/// Test 1 (URL only).
#[tokio::test(flavor = "multi_thread")]
async fn url_only_registers_and_calls() -> Result<()> {
    harnx_core::require_nextest();
    let Some(PlainRun {
        broker,
        upstream,
        mut remote,
        registration,
    }) = PlainRun::start("plain").await?
    else {
        return Ok(());
    };
    assert_eq!(registration.server, "plain");
    assert_eq!(tool_names(&registration), sorted(UPSTREAM_TOOLS));

    let result = ok(remote.call(&broker, "echo", text_args("hi")).await?)?;
    assert!(super::fixture::first_text(&result).contains("\"text\":\"hi\""));
    assert_eq!(upstream.state.executed.names(), vec!["echo"]);
    assert_eq!(upstream.state.last_call_header("authorization"), None);

    remote.shutdown().await?;
    upstream.shutdown().await;
    Ok(())
}

/// Test 1 (bearer).
#[tokio::test(flavor = "multi_thread")]
async fn bearer_token_registers_and_calls_with_the_token() -> Result<()> {
    harnx_core::require_nextest();
    let Some(broker) = Broker::start().await? else {
        return Ok(());
    };
    let upstream = MockUpstream::spawn().await?;
    upstream
        .state
        .require("authorization", "Bearer shared-bearer-91c2");
    let (mut remote, registration) = Launch::new(
        "bearer",
        &[
            "--url",
            &upstream.url,
            "--bearer-token",
            "shared-bearer-91c2",
        ],
    )
    .start(&broker)
    .await?;
    assert_eq!(tool_names(&registration), sorted(UPSTREAM_TOOLS));

    ok(remote.call(&broker, "echo", text_args("hi")).await?)?;
    assert_eq!(
        upstream.state.last_call_header("authorization").as_deref(),
        Some("Bearer shared-bearer-91c2")
    );
    assert_eq!(upstream.state.unauthorized.load(Ordering::SeqCst), 0);

    remote.shutdown().await?;
    upstream.shutdown().await;
    Ok(())
}

/// Test 1 (custom `--header`, including `Authorization`): the custom
/// Authorization value is what the upstream sees, the unrelated custom
/// header arrives too, and the MCP transport's own headers are intact.
#[tokio::test(flavor = "multi_thread")]
async fn custom_headers_including_authorization_reach_the_upstream() -> Result<()> {
    harnx_core::require_nextest();
    let Some(broker) = Broker::start().await? else {
        return Ok(());
    };
    let upstream = MockUpstream::spawn().await?;
    upstream
        .state
        .require("authorization", "Token header-auth-55e1");
    upstream.state.require("x-api-key", "api-key-7d40");
    let (mut remote, _registration) = Launch::new(
        "headers",
        &[
            "--url",
            &upstream.url,
            "--header",
            "Authorization: Token header-auth-55e1",
            "--header",
            "X-Api-Key: api-key-7d40",
        ],
    )
    .start(&broker)
    .await?;

    ok(remote.call(&broker, "echo", text_args("hi")).await?)?;
    let state = &upstream.state;
    assert_eq!(
        state.last_call_header("authorization").as_deref(),
        Some("Token header-auth-55e1")
    );
    assert_eq!(
        state.last_call_header("x-api-key").as_deref(),
        Some("api-key-7d40")
    );
    assert!(state.last_call_header("accept").is_some_and(|accept| accept
        .contains("application/json")
        && accept.contains("text/event-stream")));
    assert!(state.last_call_header("mcp-session-id").is_some());
    assert!(state.last_call_header("mcp-protocol-version").is_some());

    remote.shutdown().await?;
    upstream.shutdown().await;
    Ok(())
}

/// Test 1 (mTLS): the upstream only accepts clients presenting a
/// certificate signed by its CA.
#[tokio::test(flavor = "multi_thread")]
async fn mtls_registers_and_calls() -> Result<()> {
    harnx_core::require_nextest();
    let Some(broker) = Broker::start().await? else {
        return Ok(());
    };
    let (upstream, tls) = ClientCredentialsUpstream::spawn_tls(TokenMode::Issue, 3600, false).await;
    // The TLS fixture's MCP guard also wants a known bearer token.
    upstream
        .state
        .valid_tokens
        .lock()
        .unwrap()
        .insert("mtls-static-token".into());
    let (mut remote, registration) = Launch::new(
        "mtls",
        &[
            "--url",
            &upstream.mcp_url,
            "--bearer-token",
            "mtls-static-token",
            "--tls-cert",
            &tls.cert.display().to_string(),
            "--tls-key",
            &tls.key.display().to_string(),
            "--tls-ca",
            &tls.ca.display().to_string(),
        ],
    )
    .start(&broker)
    .await?;
    assert!(tool_names(&registration).contains(&"echo".to_owned()));
    // The upstream negotiates MRTR, so outside client-credentials mode every
    // tool is published as able to ask for input.
    assert!(
        registration.tools.iter().all(|tool| tool.requests_input()),
        "{:?}",
        registration.tools
    );

    ok(remote.call(&broker, "echo", text_args("hi")).await?)?;
    assert_eq!(
        upstream.state.last_authorization.lock().unwrap().as_deref(),
        Some("Bearer mtls-static-token")
    );
    assert_eq!(upstream.state.token_exchanges.load(Ordering::SeqCst), 0);

    remote.shutdown().await?;
    upstream.shutdown().await;
    Ok(())
}

/// Test 1 (OAuth client credentials).
#[tokio::test(flavor = "multi_thread")]
async fn client_credentials_registers_and_calls_with_an_exchanged_token() -> Result<()> {
    harnx_core::require_nextest();
    let Some(OauthRun {
        broker,
        upstream,
        mut remote,
        registration,
        ..
    }) = OauthRun::start("oauth").await?
    else {
        return Ok(());
    };
    assert!(tool_names(&registration).contains(&"echo".to_owned()));
    // Same MRTR-negotiating upstream as the mTLS test, but this mode
    // withholds input requests, so no tool may be published as asking.
    assert!(
        registration.tools.iter().all(|tool| !tool.requests_input()),
        "{:?}",
        registration.tools
    );

    ok(remote.call(&broker, "echo", text_args("hi")).await?)?;
    assert_eq!(upstream.state.token_exchanges.load(Ordering::SeqCst), 1);
    assert_eq!(
        upstream.state.last_authorization.lock().unwrap().clone(),
        Some(format!("Bearer {TOKEN_PREFIX}1"))
    );

    remote.shutdown().await?;
    upstream.shutdown().await;
    Ok(())
}

/// Test 2: a worker-shaped launch publishes the worker's package and config
/// identity under the matching registry key, and calls route through it.
#[tokio::test(flavor = "multi_thread")]
async fn worker_shaped_launch_carries_package_and_config_identity() -> Result<()> {
    harnx_core::require_nextest();
    let Some(broker) = Broker::start().await? else {
        return Ok(());
    };
    let upstream = MockUpstream::spawn().await?;
    let launch =
        Launch::new("example", &["--url", &upstream.url]).identity("coding", "example-config");
    assert_eq!(launch.identity_token(), "coding__example-config__example");
    let (mut remote, registration) = launch.start(&broker).await?;

    assert_eq!(registration.server, "example");
    assert_eq!(registration.package.as_deref(), Some("coding"));
    assert_eq!(registration.config, "example-config");
    assert_eq!(registration.user_id, None);
    assert!(!registration.ownerless_only);
    assert_eq!(
        broker.registry_keys().await?,
        vec![format!(
            "{}.coding__example-config__example",
            remote.launch.scope
        )]
    );

    // Routed by the identity token, as the worker does.
    ok(remote.call(&broker, "echo", text_args("routed")).await?)?;
    assert_eq!(upstream.state.executed.names(), vec!["echo"]);

    remote.shutdown().await?;
    upstream.shutdown().await;
    Ok(())
}
