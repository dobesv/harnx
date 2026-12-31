// SPDX-License-Identifier: MIT OR Apache-2.0

//! What happens to a replica while it waits to be told a thread's oldest message. The test gets
//! the question and passes it on when it likes.

use super::support::{event, quick, until, Broker, Handler, Log, Replica};
use async_nats::{Client, Message, Subscriber};
use futures_util::StreamExt;
use harnx_slack_gateway::inbox::{InboxTimings, STREAM};
use std::time::Duration;

const HELD: &str = "harnx.test.held_reads";
const PASSED_ON: &str = "harnx.test.passed_on_reads";

struct HeldReads {
    broker: Broker,
    client: Client,
    questions: Subscriber,
}

impl HeldReads {
    async fn start() -> Option<Self> {
        let read = format!("$JS.API.STREAM.MSG.GET.{STREAM}");
        let config = format!("mappings: {{ \"{read}\": \"{HELD}\", \"{PASSED_ON}\": \"{read}\" }}");
        let broker = Broker::with_config(&config).await?;
        let client = broker.js.client();
        let questions = client.subscribe(HELD).await.unwrap();
        client.flush().await.unwrap();
        Some(Self {
            broker,
            client,
            questions,
        })
    }

    async fn next(&mut self) -> Message {
        let next = tokio::time::timeout(Duration::from_secs(60), self.questions.next());
        next.await.expect("no replica reads").unwrap()
    }

    async fn pass_on(&self, question: Message) {
        let (reply, question) = (question.reply.unwrap(), question.payload);
        let asked = self
            .client
            .publish_with_reply(PASSED_ON, reply, question)
            .await;
        asked.unwrap();
    }
}

/// Several threads, because a replica that looked at the lost lease and the message in random
/// order would sometimes get one right.
const THREADS: usize = 8;

#[tokio::test]
async fn no_event_is_started_once_the_lease_is_lost() {
    harnx_core::require_nextest();
    let Some(mut reads) = HeldReads::start().await else {
        return;
    };
    let logged = Log::install();
    let inbox = reads.broker.inbox(InboxTimings {
        lease: Duration::from_secs(3),
        // Nobody gets to look at a thread a second time.
        busy_delay: Duration::from_secs(3600),
        ..quick()
    });
    let inbox = inbox.await;
    for thread in 0..THREADS as u32 {
        for id in [format!("first-{thread}"), format!("second-{thread}")] {
            inbox.save(&event(thread, &id)).await.unwrap();
        }
    }
    let mut answers = reads.client.subscribe("$JS.ACK.>").await.unwrap();
    reads.client.flush().await.unwrap();
    let handler = Handler::instant();
    let replica = Replica::start(inbox, handler.clone());
    for _ in 0..THREADS {
        let first = reads.next().await;
        reads.pass_on(first).await;
    }
    let mut held = Vec::new();
    for _ in 0..THREADS {
        held.push(reads.next().await);
    }

    let leases = reads.broker.js.get_key_value("harnx_leases").await.unwrap();
    for thread in 0..THREADS {
        let key = format!("sessions/slack-D1-1700000000.{thread:06}/slack-events/lock");
        leases.purge(key).await.unwrap();
    }
    let all_lost = async || logged.text().matches("nats lease lost").count() == THREADS;
    until("the replica knows that it lost the leases", all_lost).await;
    for second in held {
        reads.pass_on(second).await;
    }
    // One for each delivery: the first events' lost their thread, the second events' found it
    // taken.
    let mut looks = 0;
    while looks < 2 * THREADS {
        let answer = tokio::time::timeout(Duration::from_secs(60), answers.next());
        let answer = answer.await.expect("a delivery is not answered").unwrap();
        looks += usize::from(answer.payload.starts_with(b"-NAK"));
    }

    let seen = handler.seen();
    assert!(seen.iter().all(|id| id.starts_with("first-")), "{seen:?}");
    assert_eq!(reads.broker.stored().await, THREADS as u64);
    replica.stop().await;
}

#[tokio::test]
async fn no_event_is_started_after_shutdown() {
    let Some(mut reads) = HeldReads::start().await else {
        return;
    };
    let inbox = reads.broker.inbox(quick()).await;
    inbox.save(&event(1, "E1")).await.unwrap();
    let handler = Handler::instant();
    let replica = Replica::start(inbox, handler.clone());
    let read = reads.next().await;
    replica.begin_shutdown();
    reads.pass_on(read).await;
    replica.stop().await;

    assert_eq!(handler.seen(), [""; 0]);
    assert_eq!(reads.broker.stored().await, 1);
}
