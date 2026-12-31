// SPDX-License-Identifier: MIT OR Apache-2.0

//! Who may use which agent and session.

use super::support::{first, reply, stored, Gateway, Setup, FIRST, REPLY};
use harnx_runtime::nats_session_metadata::{
    session_listeners, SessionInitializer, SessionMetadata,
};
use harnx_slack_gateway::{inbox::DmEvent, records::ThreadRecord};

fn no_agent(name: &str) -> String {
    format!("There's no agent called `{name}`, or you don't have access to it.")
}

#[tokio::test]
async fn an_agent_the_person_cannot_see_reads_like_a_missing_one() {
    let Some(gateway) = Gateway::start().await else {
        return;
    };
    gateway.pass_on(&first("harnx/secret: hello")).await;
    gateway.pass_on(&first("harnx/missing: hello")).await;
    assert_eq!(gateway.answers(), [no_agent("secret"), no_agent("missing")]);
    assert!(gateway.statuses().is_empty());

    // The mistake doesn't tie the thread to that agent.
    assert_eq!(gateway.thread_record().await, None);
    gateway.pass_on(&reply("harnx/coder: hello")).await;
    assert_eq!(gateway.session().await.agent, "coder");
}

/// The same person of another team is another person too.
#[tokio::test]
async fn another_person_cannot_use_the_session() {
    let setup = Setup {
        access: Some("rules:\n  - agents: ['*']\n    users: ['slack:*']\n"),
        ..Default::default()
    };
    let Some(gateway) = Gateway::with(setup).await else {
        return;
    };
    gateway.pass_on(&first("hello")).await;
    let record = gateway.session().await;
    let of_another_user = DmEvent {
        user: "U2".into(),
        ..reply("let me in")
    };
    let of_another_team = DmEvent {
        team: "T2".into(),
        ..reply("let me in")
    };
    gateway.pass_on(&of_another_user).await;
    gateway.pass_on(&of_another_team).await;

    assert_eq!(gateway.answers(), [no_agent("helper"), no_agent("helper")]);
    assert_eq!(
        gateway.prompts(&record.storage_key).await,
        stored(&[(FIRST, "hello")])
    );
    assert_eq!(gateway.session().await, record);
}

/// The admin scope alone is enough, also without owning the session.
#[tokio::test]
async fn an_admin_may_use_another_persons_session() {
    let setup = Setup {
        access: Some(
            "rules:
  - {agents: [helper], users: ['slack:T1:U1']}
  - {agents: [helper], users: ['slack:T1:U2'], scopes: [admin]}
",
        ),
        ..Default::default()
    };
    let Some(gateway) = Gateway::with(setup).await else {
        return;
    };
    gateway.pass_on(&first("hello")).await;
    let of_the_admin = DmEvent {
        user: "U2".into(),
        ..reply("let me help")
    };
    gateway.pass_on(&of_the_admin).await;

    let key = gateway.session().await.storage_key;
    assert_eq!(
        gateway.prompts(&key).await,
        stored(&[(FIRST, "hello"), (REPLY, "let me help")])
    );
    assert!(gateway.answers().is_empty());
}

const ALIASES: &str = "- name: Alice
  identities: ['alice@example.com', 'slack:T1:U1']
  groups: [builders]
";

#[tokio::test]
async fn aliases_grant_access() {
    let setup = Setup {
        access: Some(
            "rules:
  - {agents: [helper], users: ['alice@example.com']}
  - {agents: [coder], groups: [builders]}
",
        ),
        users: Some(ALIASES),
        ..Default::default()
    };
    let Some(gateway) = Gateway::with(setup).await else {
        return;
    };
    // A session that the same person started on the web.
    let session =
        SessionInitializer::named("helper", Default::default()).with_user_id("alice@example.com");
    let session = SessionMetadata::new("web-1", session);
    let key = session.storage_key();
    gateway.harnx.metadata.create(&session).await.unwrap();
    let record = ThreadRecord {
        agent: "helper".into(),
        session_id: "web-1".into(),
        storage_key: key.clone(),
        user: "U1".into(),
        team: "T1".into(),
        session_created: true,
        first_message: first("").ts,
    };
    let thread = first("").thread;
    let linked = gateway.records.put_thread(&thread, None, &record);
    linked.await.unwrap();
    gateway.pass_on(&reply("hello from Slack")).await;

    assert_eq!(
        gateway.prompts(&key).await,
        stored(&[(REPLY, "hello from Slack")])
    );
    let metadata = gateway.metadata(&key).await.unwrap();
    assert!(session_listeners(&metadata).unwrap().contains("slack"));
    assert!(gateway.answers().is_empty());

    // The groups count too, and are kept with a new session.
    let elsewhere = DmEvent {
        thread: harnx_slack_gateway::slack::ThreadRef {
            channel: "D2".into(),
            ..thread
        },
        ..first("harnx/coder: hello")
    };
    gateway.pass_on(&elsewhere).await;
    let record = gateway.records.thread(&elsewhere.thread).await.unwrap();
    let metadata = gateway.metadata(&record.unwrap().storage_key).await;
    let principals = harnx_runtime::nats_session_metadata::user_principals(&metadata.unwrap());
    assert_eq!(principals.user_id.as_deref(), Some("slack:T1:U1"));
    assert_eq!(principals.users, ["alice@example.com", "slack:T1:U1"]);
    assert_eq!(principals.groups, ["builders"]);
}

#[tokio::test]
async fn without_rules_everyone_may_use_every_agent() {
    let setup = Setup {
        access: None,
        ..Default::default()
    };
    let Some(gateway) = Gateway::with(setup).await else {
        return;
    };
    gateway.pass_on(&first("harnx/secret: hello")).await;
    gateway.pass_on(&reply("and more")).await;
    assert_eq!(gateway.session().await.agent, "secret");
    assert!(gateway.answers().is_empty());
}
