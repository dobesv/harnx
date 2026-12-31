// SPDX-License-Identifier: MIT OR Apache-2.0

//! What stops the gateway before it connects to anything. The cluster these tests name has no
//! broker, so a check that ran too late would report the connection instead.

use crate::{
    fake_slack::FakeSlack,
    support::{settings, ConfigDir},
};
use harnx_healthz::Readiness;
use harnx_slack_gateway::{cli::Settings, run};
use std::process::Stdio;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

const PROGRAM: &str = env!("CARGO_BIN_EXE_harnx-slack-gateway");
const NO_BROKER: &str = "nats://127.0.0.1:1";

async fn startup_error(settings: Settings) -> String {
    let error = run(settings, Readiness::default(), CancellationToken::new())
        .await
        .unwrap_err();
    format!("{error:#}")
}

#[tokio::test]
async fn refuses_to_start_without_access_rules() {
    let config = ConfigDir::new();
    config.write("agents/helper.md", "Help.\n");
    config.write_cluster("shared", NO_BROKER);

    let error = startup_error(settings()).await;
    assert!(error.contains("access.yaml"), "{error}");
    assert!(error.contains("--allow-everyone"), "{error}");
}

#[tokio::test]
async fn refuses_to_start_with_broken_access_rules_even_when_everyone_is_allowed() {
    let config = ConfigDir::new();
    config.write("agents/helper.md", "Help.\n");
    config.write("access.yaml", "rules: 5\n");
    config.write_cluster("shared", NO_BROKER);

    let error = startup_error(Settings {
        open_access: true,
        ..settings()
    })
    .await;
    assert!(error.contains("access.yaml"), "{error}");
}

#[tokio::test]
async fn refuses_to_start_when_the_default_agent_is_missing() {
    let config = ConfigDir::new();
    config.write_cluster("shared", NO_BROKER);

    let error = startup_error(Settings {
        open_access: true,
        ..settings()
    })
    .await;
    assert!(error.contains("no agent called `helper`"), "{error}");
}

/// A backtrace would hide the message.
#[tokio::test]
async fn a_failed_start_prints_one_line() {
    let config = ConfigDir::new();
    config.write("packages/dev/agents/coder.md", "Code.\n");
    config.write_cluster("shared", NO_BROKER);
    config.write("bot", "xoxb-test\n");
    config.write("app", "xapp-test\n");

    let slack = FakeSlack::start().await;
    let run = async |agent: &str| {
        let ended = Command::new(PROGRAM)
            .args(["--cluster", "shared", "--default-agent", agent])
            .args(["--allow-everyone", "--slack-api-url", slack.url.as_str()])
            .arg("--bot-token-file")
            .arg(config.path().join("bot"))
            .arg("--app-token-file")
            .arg(config.path().join("app"))
            .env("RUST_BACKTRACE", "1")
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output()
            .await
            .unwrap();
        assert_eq!(ended.status.code(), Some(1));
        String::from_utf8(ended.stderr).unwrap()
    };
    let missing = "error: there is no agent called";
    assert_eq!(
        run("coder").await,
        format!("{missing} `coder` for --default-agent. Did you mean `dev/coder`?\n")
    );
    assert_eq!(
        run("helper").await,
        format!("{missing} `helper` for --default-agent\n")
    );
    // The settings are read before anything else starts.
    config.write("bot", "");
    let error = run("coder").await;
    assert!(error.starts_with("error: "), "{error}");
    assert_eq!(error.lines().count(), 1, "{error}");
}

#[tokio::test]
async fn access_rules_can_be_in_another_file() {
    let config = ConfigDir::new();
    config.write(
        "other/rules.yaml",
        "rules:\n  - agents: [helper]\n    users: [U1]\n",
    );
    config.write_cluster("shared", NO_BROKER);

    // The missing agent is what is checked next, so the rules were accepted.
    let error = startup_error(Settings {
        access_rules: Some(config.path().join("other/rules.yaml")),
        ..settings()
    })
    .await;
    assert!(error.contains("no agent called `helper`"), "{error}");
}

#[tokio::test]
async fn a_missing_access_rules_file_is_an_error_even_when_everyone_is_allowed() {
    let config = ConfigDir::new();
    config.write("agents/helper.md", "Help.\n");
    config.write_cluster("shared", NO_BROKER);

    let error = startup_error(Settings {
        access_rules: Some(config.path().join("gone.yaml")),
        open_access: true,
        ..settings()
    })
    .await;
    assert!(error.contains("gone.yaml"), "{error}");
}

#[tokio::test]
async fn a_broken_cluster_file_is_reported_as_such() {
    let config = ConfigDir::new();
    config.write("agents/helper.md", "Help.\n");
    config.write_cluster("shared", NO_BROKER);
    config.write("nats_servers/other.yaml", "url: [\n");

    let error = startup_error(Settings {
        open_access: true,
        default_agent: "remote".into(),
        ..settings()
    })
    .await;
    assert!(error.contains("other.yaml"), "{error}");
    assert!(!error.contains("no agent called"), "{error}");
}

#[tokio::test]
async fn an_unknown_cluster_is_reported_as_such() {
    let config = ConfigDir::new();
    config.write_cluster("shared", NO_BROKER);

    let error = startup_error(Settings {
        open_access: true,
        cluster: "shraed".into(),
        ..settings()
    })
    .await;
    assert!(error.contains("nats_servers/shraed.yaml"), "{error}");
}
