// SPDX-License-Identifier: MIT OR Apache-2.0

//! A prompt that another replica stores while this one checks for it. The test passes on the reads
//! of the bucket with the sessions' records, and holds one of them.

use super::support::{first, reply, stored, Gateway, Setup, FIRST, REPLY};
use async_nats::{Client, Message};
use futures_util::StreamExt;
use harnx_core::{
    message::{MessageContent, MessageRole},
    session::SessionLogEntry,
};
use harnx_slack_gateway::inbox::{Attempt, DmEvent, HandleDm, Handled};
use std::time::Duration;
use tokio::sync::{mpsc, watch};

const READ: &str = "$JS.API.STREAM.MSG.GET.KV_harnx_sessions";
const HELD: &str = "harnx.test.held_reads";
const PASSED_ON: &str = "harnx.test.passed_on_reads";

/// Passes on every read. Once armed, it keeps the first one that asks for the running turn after
/// one that asked which turn a prompt joined.
struct Reads {
    client: Client,
    armed: watch::Sender<bool>,
    held: mpsc::Receiver<Message>,
}

impl Reads {
    async fn start(client: Client) -> Self {
        let mut reads = client.subscribe(HELD).await.unwrap();
        client.flush().await.unwrap();
        let (armed, is_armed) = watch::channel(false);
        let (hold, held) = mpsc::channel(1);
        let passing_on = client.clone();
        tokio::spawn(async move {
            let mut asked_for_binding = false;
            while let Some(read) = reads.next().await {
                let asked = String::from_utf8_lossy(&read.payload);
                asked_for_binding |= *is_armed.borrow() && asked.contains("/prompt_admissions/");
                if asked_for_binding && asked.contains("/admission_head") && hold.capacity() > 0 {
                    asked_for_binding = false;
                    hold.send(read).await.unwrap();
                } else {
                    pass_on(&passing_on, read).await;
                }
            }
        });
        Self {
            client,
            armed,
            held,
        }
    }

    async fn next_held(&mut self) -> Message {
        let held = tokio::time::timeout(Duration::from_secs(60), self.held.recv());
        let held = held.await.expect("nobody asks for the running turn");
        self.armed.send_replace(false);
        held.unwrap()
    }
}

async fn pass_on(client: &Client, read: Message) {
    let passed_on = client.publish_with_reply(PASSED_ON, read.reply.unwrap(), read.payload);
    passed_on.await.unwrap();
}

/// The first replica lost the thread while its prompt was on the way. The second one finds no
/// prompt. Then the prompt arrives, its turn ends and another turn starts.
#[tokio::test]
async fn a_prompt_that_arrives_during_the_check_is_not_added_again() {
    let setup = Setup {
        broker_config: format!(
            "mappings: {{ \"{READ}\": \"{HELD}\", \"{PASSED_ON}\": \"{READ}\" }}"
        ),
        ..Default::default()
    };
    // The gateway reads records while it starts, so someone has to pass them on by then.
    let mut reads = None;
    let relay = async |client| reads = Some(Reads::start(client).await);
    let Some(gateway) = Gateway::with_relay(setup, relay).await else {
        return;
    };
    let mut reads = reads.unwrap();
    gateway.pass_on(&first("hello")).await;
    let key = gateway.session().await.storage_key;
    let metadata = &gateway.harnx.metadata;
    let joined = metadata.bind_prompt_admission(&key, REPLY, FIRST);
    joined.await.unwrap();

    reads.armed.send_replace(true);
    let handling = tokio::spawn({
        let handler = gateway.handler.clone();
        async move { handler.handle(reply("and more"), Attempt::Normal).await }
    });
    let read = reads.next_held().await;
    let prompt = SessionLogEntry::Message {
        id: Some(REPLY.into()),
        role: MessageRole::User,
        content: MessageContent::Text("and more".into()),
        timestamp: None,
        fence_token: None,
    };
    let arriving = gateway.log(&key);
    arriving.append_event_async(&prompt).await.unwrap();
    gateway.end_turn(&key).await;
    let next = DmEvent {
        event_id: "E3".into(),
        ts: "1700000120.000300".into(),
        ..reply("next")
    };
    gateway.pass_on(&next).await;
    pass_on(&reads.client, read).await;
    assert_eq!(handling.await.unwrap(), Handled::Done);

    let third = "slack-D1-1700000120-000300";
    assert_eq!(
        gateway.prompts(&key).await,
        stored(&[(FIRST, "hello"), (REPLY, "and more"), (third, "next")])
    );
}
