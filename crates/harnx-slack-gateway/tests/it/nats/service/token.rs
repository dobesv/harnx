// SPDX-License-Identifier: MIT OR Apache-2.0

//! A bot token that Slack doesn't take. The app-level token has no part in this: a gateway with a
//! wrong one gets no connection, so it isn't ready.

use super::{super::prompt::support::Gateway, support::Service};
use crate::fake_slack::FakeAnswer;
use std::time::Duration;

const METHOD: &str = "auth.test";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_bot_token_stops_the_start() {
    let Some(gateway) = Gateway::start().await else {
        return;
    };
    for code in [
        "invalid_auth",
        "account_inactive",
        "token_revoked",
        "token_expired",
        "not_authed",
        "not_allowed_token_type",
    ] {
        gateway.slack.fail_next(METHOD, FakeAnswer::Code(code));
        let service = Service::start(&gateway.slack);
        let readiness = service.readiness.clone();
        let ended = tokio::time::timeout(Duration::from_secs(20), service.end()).await;
        let error = ended.expect("the gateway runs").unwrap_err();
        let error = format!("{error:#}");
        for part in [code, "--bot-token-file", "HARNX_SLACK_BOT_TOKEN"] {
            assert!(error.contains(part), "{part} is missing: {error}");
        }
        // The fake's answer has the token, like everything else in the request.
        assert!(!error.contains("xoxb"), "{error}");
        assert!(!readiness.is_ready());
    }
    let opened = gateway.slack.calls("apps.connections.open");
    assert!(opened.is_empty(), "it asked for a connection");
}

/// Slack says nothing about the token then, and may work again soon.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_gateway_starts_while_slack_cannot_check_the_token() {
    let Some(gateway) = Gateway::start().await else {
        return;
    };
    for answer in [
        FakeAnswer::Status(503),
        FakeAnswer::RateLimited(3600),
        FakeAnswer::Code("team_added_to_org"),
        FakeAnswer::Html,
        FakeAnswer::Hang,
    ] {
        let calls = gateway.slack.calls(METHOD).len();
        gateway.slack.fail_next(METHOD, answer);
        Service::started(&gateway.slack).await.stop().await;
        assert_eq!(gateway.slack.calls(METHOD).len(), calls + 1, "{answer:?}");
    }
}
