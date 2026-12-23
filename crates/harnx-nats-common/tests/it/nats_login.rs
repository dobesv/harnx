//! Logging in to a real `nats-server` that names its users.
//!
//! async-nats never reads credentials from the server URL, so without help a
//! `nats://user:password@host` endpoint connects anonymously: refused by a
//! broker that requires a login, and silently someone else on a broker with
//! `no_auth_user`. These tests ask the broker who the connection is.

use anyhow::{Context, Result};
use harnx_nats_common::connect::NatsEndpoint;

/// `app`'s password needs escaping in a URL, in more than one way.
const PASSWORD: &str = "p@ss/w%rd";
const PASSWORD_IN_URL: &str = "p%40ss%2Fw%25rd";

/// `no_auth_user` makes an ignored credential visible: the connection
/// succeeds as `anonymous`, and only the broker's answer gives it away.
fn config_with_users() -> String {
    format!(
        "no_auth_user: anonymous\n\
         authorization {{ users: [\n\
         {{ user: anonymous, password: unused }},\n\
         {{ user: app, password: {PASSWORD:?} }},\n\
         {{ user: other, password: other-password }}\n\
         ] }}\n"
    )
}

/// `endpoint_url` with `userinfo` written into it.
fn with_userinfo(url: &str, userinfo: &str) -> String {
    url.replacen("nats://", &format!("nats://{userinfo}@"), 1)
}

/// The user the broker says `endpoint`'s connection is logged in as.
async fn logged_in_as(endpoint: &NatsEndpoint) -> Result<String> {
    let client = endpoint.connect().await?;
    let reply = client.request("$SYS.REQ.USER.INFO", "".into()).await?;
    let info: serde_json::Value = serde_json::from_slice(&reply.payload)?;
    info["data"]["user"]
        .as_str()
        .map(str::to_owned)
        .with_context(|| format!("no user in {info}"))
}

#[tokio::test]
async fn a_user_and_password_in_the_url_log_in_as_that_user() -> Result<()> {
    harnx_core::require_nextest();
    let Some(server) = harnx_test_bins::spawn_configured_nats_server(&config_with_users()).await?
    else {
        return Ok(());
    };
    let endpoint = NatsEndpoint {
        url: with_userinfo(server.url(), &format!("app:{PASSWORD_IN_URL}")),
        ..Default::default()
    };
    assert_eq!(logged_in_as(&endpoint).await?, "app");
    Ok(())
}

/// The settings win over the URL, whose credentials may be a shared default.
#[tokio::test]
async fn user_and_password_settings_win_over_the_url() -> Result<()> {
    harnx_core::require_nextest();
    let Some(server) = harnx_test_bins::spawn_configured_nats_server(&config_with_users()).await?
    else {
        return Ok(());
    };
    let endpoint = NatsEndpoint {
        url: with_userinfo(server.url(), "other:other-password"),
        user: Some("app".into()),
        password: Some(PASSWORD.into()),
        ..Default::default()
    };
    assert_eq!(logged_in_as(&endpoint).await?, "app");
    Ok(())
}

/// A worker's environment carries `HARNX_NATS_TOKEN` whatever its broker
/// checks, so a token must not hide the user.
#[tokio::test]
async fn a_token_does_not_suppress_the_user() -> Result<()> {
    harnx_core::require_nextest();
    let Some(server) = harnx_test_bins::spawn_configured_nats_server(&config_with_users()).await?
    else {
        return Ok(());
    };
    let endpoint = NatsEndpoint {
        url: with_userinfo(server.url(), &format!("app:{PASSWORD_IN_URL}")),
        token: Some("unused".into()),
        ..Default::default()
    };
    assert_eq!(logged_in_as(&endpoint).await?, "app");
    Ok(())
}

/// The connect error names the broker and hides the credentials.
#[tokio::test]
async fn a_refused_login_does_not_print_the_password() -> Result<()> {
    harnx_core::require_nextest();
    let Some(server) = harnx_test_bins::spawn_configured_nats_server(&config_with_users()).await?
    else {
        return Ok(());
    };
    let endpoint = NatsEndpoint {
        url: with_userinfo(server.url(), "app:hunter2"),
        ..Default::default()
    };
    let error = format!(
        "{:#}",
        endpoint.connect().await.expect_err("wrong password")
    );
    let address = server.url().trim_start_matches("nats://");
    assert!(error.contains(&format!("nats://***@{address}")), "{error}");
    assert!(!error.contains("hunter2"), "{error}");
    Ok(())
}
