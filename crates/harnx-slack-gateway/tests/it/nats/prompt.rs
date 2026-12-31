// SPDX-License-Identifier: MIT OR Apache-2.0

//! From a DM to a prompt in a session. No worker runs here, so prompts stay as they are stored.

mod access;
mod answers;
mod faults;
mod races;
pub mod support;

use harnx_core::user_principals::from_resolved;
use harnx_runtime::nats_session_metadata::{session_listeners, session_properties};
use harnx_slack_gateway::{
    prompt::LISTENER,
    records::{SyncRecord, ThreadRecord, BUCKET},
};
use support::{first, reply, stored, thread, Gateway, ACTIVATIONS, FIRST, REPLY};

#[tokio::test]
async fn a_first_dm_creates_a_session_with_listener_and_owner() {
    let Some(gateway) = Gateway::start().await else {
        return;
    };
    gateway.pass_on(&first("hello")).await;

    let record = gateway.session().await;
    let key = record.storage_key.clone();
    assert_eq!(
        record,
        ThreadRecord {
            agent: "helper".into(),
            session_id: record.session_id.clone(),
            storage_key: harnx_core::session_identity::session_key(
                Some("helper"),
                &record.session_id
            ),
            user: "U1".into(),
            team: "T1".into(),
            session_created: true,
            first_message: first("").ts,
        }
    );
    let metadata = gateway.metadata(&key).await.expect("the session exists");
    assert_eq!(metadata.agent.name(), Some("helper"));
    assert_eq!(metadata.session_id, record.session_id);
    let listeners = session_listeners(&metadata).unwrap();
    assert_eq!(listeners.into_iter().collect::<Vec<_>>(), [LISTENER]);
    let properties = session_properties(&metadata).unwrap();
    assert_eq!(properties.text("user_id"), Some("slack:T1:U1"));
    assert_eq!(
        properties.user_principals(),
        from_resolved(Some("slack:T1:U1"), None, &[], &[])
    );

    assert_eq!(gateway.prompts(&key).await, stored(&[(FIRST, "hello")]));
    assert_eq!(
        gateway.sync_records().await,
        [SyncRecord {
            thread: Some(thread()),
            user: "U1".into(),
            team: "T1".into(),
            agent: "helper".into(),
            session_id: record.session_id,
            ..Default::default()
        }]
    );
    assert!(gateway.has_notice(&key).await);
    assert_eq!(gateway.statuses(), ["processing"]);
    assert!(gateway.answers().is_empty());

    let activations = gateway.harnx.js.stream_by_subject(ACTIVATIONS).await;
    let activations = gateway.harnx.js.get_stream(activations.unwrap()).await;
    let activation = activations.unwrap();
    let activation = activation.get_last_raw_message_by_subject(ACTIVATIONS);
    let activation = String::from_utf8(activation.await.unwrap().payload.to_vec()).unwrap();
    assert!(activation.contains(&key), "{activation}");
}

#[tokio::test]
async fn the_agent_gets_what_the_person_typed() {
    let Some(gateway) = Gateway::start().await else {
        return;
    };
    let typed = "harnx/coder: is a &lt; b &amp;&amp; c? <https://x.example/?a=1&amp;b=2>";
    gateway.pass_on(&first(typed)).await;
    let record = gateway.session().await;
    assert_eq!(record.agent, "coder");
    let prompt = "is a < b && c? https://x.example/?a=1&b=2";
    assert_eq!(
        gateway.prompts(&record.storage_key).await,
        stored(&[(FIRST, prompt)])
    );
}

/// A very fast reply ends the status, and must not do so before it was set.
#[tokio::test]
async fn the_status_is_set_before_the_prompt_is_stored() {
    let Some(gateway) = Gateway::start().await else {
        return;
    };
    gateway.slack.slow_down(std::time::Duration::from_secs(1));
    let handling = tokio::spawn({
        let handler = gateway.handler.clone();
        async move {
            use harnx_slack_gateway::inbox::{Attempt, HandleDm};
            handler.handle(first("hello"), Attempt::Normal).await
        }
    });
    super::inbox::support::until("the status is set", async || !gateway.statuses().is_empty())
        .await;
    let key = gateway.session().await.storage_key;
    assert!(gateway.prompts(&key).await.is_empty());
    handling.await.unwrap();
    assert_eq!(gateway.prompts(&key).await.len(), 1);
}

#[tokio::test]
async fn a_reply_goes_to_the_same_session() {
    let Some(gateway) = Gateway::start().await else {
        return;
    };
    gateway.pass_on(&first("hello")).await;
    let record = gateway.session().await;
    gateway.end_turn(&record.storage_key).await;
    gateway.pass_on(&reply("and more")).await;

    assert_eq!(gateway.session().await, record);
    assert_eq!(
        gateway.prompts(&record.storage_key).await,
        stored(&[(FIRST, "hello"), (REPLY, "and more")])
    );
    assert_eq!(gateway.sync_records().await.len(), 1);
}

/// The broker removes a record 90 days after it was last written.
#[tokio::test]
async fn each_message_keeps_the_threads_record_for_longer() {
    let Some(gateway) = Gateway::start().await else {
        return;
    };
    let bucket = gateway.broker.js.get_key_value(BUCKET).await.unwrap();
    let written = async || {
        let entry = bucket.entry("threads.D1.1700000000-000100").await;
        entry.unwrap().unwrap()
    };
    gateway.pass_on(&first("hello")).await;
    let before = written().await;
    gateway.pass_on(&reply("and more")).await;
    let after = written().await;
    assert_eq!(after.value, before.value);
    assert!(after.created > before.created);
}

/// Without a worker the first prompt's turn never ends, which is what a running one looks like to
/// a client.
#[tokio::test]
async fn a_reply_during_a_run_steers_it() {
    let Some(gateway) = Gateway::start().await else {
        return;
    };
    gateway.pass_on(&first("hello")).await;
    gateway.pass_on(&reply("faster, please")).await;

    let key = gateway.session().await.storage_key;
    assert_eq!(
        gateway.prompts(&key).await,
        stored(&[(FIRST, "hello"), (REPLY, "faster, please")])
    );
    let joined = gateway.harnx.metadata.prompt_admission_binding(&key, REPLY);
    assert_eq!(joined.await.unwrap().as_deref(), Some(FIRST));
}

#[tokio::test]
async fn a_prefix_picks_the_agent_only_at_the_start_of_a_thread() {
    let Some(gateway) = Gateway::start().await else {
        return;
    };
    gateway.pass_on(&first("harnx/coder: fix\nthis")).await;
    let record = gateway.session().await;
    assert_eq!(record.agent, "coder");
    gateway.pass_on(&reply("harnx/helper: hello")).await;

    assert_eq!(gateway.session().await, record);
    assert_eq!(
        gateway.prompts(&record.storage_key).await,
        stored(&[(FIRST, "fix\nthis"), (REPLY, "harnx/helper: hello")])
    );
}

/// The thread may be older than the gateway, or its first message got no session.
#[tokio::test]
async fn a_prefix_counts_in_a_reply_when_the_thread_has_no_session() {
    let Some(gateway) = Gateway::start().await else {
        return;
    };
    gateway.pass_on(&reply("harnx/coder: hello")).await;
    let record = gateway.session().await;
    assert_eq!(record.agent, "coder");
    assert_eq!(
        gateway.prompts(&record.storage_key).await,
        stored(&[(REPLY, "hello")])
    );
}

#[tokio::test]
async fn a_deleted_session_is_replaced() {
    let Some(gateway) = Gateway::start().await else {
        return;
    };
    gateway.pass_on(&first("harnx/coder: hello")).await;
    let old = gateway.session().await;
    gateway.delete_session(&old).await;
    // Handled twice, the message still counts as a reply, in which a prefix is ordinary text.
    for _ in 0..2 {
        gateway.pass_on(&reply("harnx/helper:")).await;
    }

    let new = gateway.session().await;
    assert_ne!(new.session_id, old.session_id);
    assert_eq!(new.agent, "coder");
    assert!(new.session_created);
    assert_eq!(
        gateway.prompts(&new.storage_key).await,
        stored(&[(REPLY, "harnx/helper:")])
    );
    assert_eq!(gateway.sync_records().await.len(), 1);
    assert_eq!(
        gateway.answers(),
        ["_The earlier session was deleted, so this starts a new one._"]
    );
}
