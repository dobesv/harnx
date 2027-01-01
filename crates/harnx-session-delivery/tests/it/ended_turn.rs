// SPDX-License-Identifier: MIT OR Apache-2.0

//! A turn can end after a prompt was admitted to it and before the prompt is appended. Delivering
//! the prompt again under the same admission id has to reach the session, once.

use crate::support::{local_route, Broker};
use harnx_core::session::SessionLogEntry;
use harnx_runtime::{
    config::LOCAL_CLUSTER_KEY, nats_session_log::NatsSessionLog,
    session_log_layout::SessionLogLayout, NatsSession,
};
use harnx_session_delivery::{DeliveryOutcome, DeliveryTarget, SessionDelivery};

const ID: &str = "delivered";

struct Turns<'a> {
    broker: &'a Broker,
    session: NatsSession,
    target: DeliveryTarget,
}

impl<'a> Turns<'a> {
    async fn new(broker: &'a Broker, layout: SessionLogLayout) -> Self {
        let route = local_route();
        let session = broker.open(LOCAL_CLUSTER_KEY, &route, layout).await;
        let target = broker.target(session.storage_key(), route).await;
        Self {
            broker,
            session,
            target,
        }
    }

    fn key(&self) -> &str {
        self.session.storage_key()
    }

    /// Starts a turn, which runs until [`Self::end`]. Returns its prompt's place in the log, or
    /// an error if another turn runs.
    async fn try_start(&self, id: &str) -> anyhow::Result<u64> {
        let session = self.session.clone().with_external_admission();
        let session = session.with_admission_id(id.into());
        Ok(session.enqueue_text("work").await?.user_msg_seq())
    }

    async fn start(&self, id: &str) -> u64 {
        self.try_start(id).await.unwrap()
    }

    /// Ends the turn as its worker would, having answered everything up to `through`.
    async fn end(&self, through: u64) {
        NatsSessionLog::new(self.broker.js.clone(), self.key())
            .append_event_async(&SessionLogEntry::TurnEnd {
                context_tokens: None,
                through_seq: through,
                fence_token: 1,
                timestamp: None,
                usage: None,
            })
            .await
            .unwrap();
    }

    /// Admits the prompt to turn `id`, as a delivery does before it appends.
    async fn admit_to(&self, id: &str) {
        self.session
            .metadata_store()
            .bind_prompt_admission(self.key(), ID, id)
            .await
            .unwrap();
    }

    async fn joined(&self) -> String {
        self.session
            .metadata_store()
            .prompt_admission_binding(self.key(), ID)
            .await
            .unwrap()
            .unwrap()
    }

    async fn deliver(&self) -> u64 {
        let delivery = &self.broker.delivery;
        match delivery.deliver_text(&self.target, ID, "feedback").await {
            Ok(DeliveryOutcome::Enqueued { seq, .. }) => seq,
            other => panic!("not delivered: {other:?}"),
        }
    }

    async fn delivered(&self) -> usize {
        let messages = self.broker.user_messages(self.key()).await;
        messages.iter().filter(|(id, _)| id == ID).count()
    }
}

#[tokio::test]
async fn a_prompt_whose_turn_ended_is_delivered_by_the_next_attempt() {
    let broker = Broker::start().await;
    for layout in [SessionLogLayout::Cohort, SessionLogLayout::Legacy] {
        let turns = Turns::new(&broker, layout).await;
        let first = turns.start("first").await;
        turns.admit_to("first").await;
        turns.end(first).await;

        let seq = turns.deliver().await;
        assert_eq!(turns.joined().await, ID, "it gets a turn of its own");
        turns.end(seq).await;
        assert_eq!(turns.deliver().await, seq);
        assert_eq!(turns.delivered().await, 1);
    }
}

#[tokio::test]
async fn other_prompts_in_between_change_nothing() {
    let broker = Broker::start().await;
    let turns = Turns::new(&broker, SessionLogLayout::Cohort).await;
    let first = turns.start("first").await;
    turns.admit_to("first").await;
    turns.end(first).await;
    let second = turns.start("second").await;
    turns.end(second).await;
    turns.start("third").await;

    let seq = turns.deliver().await;
    assert_eq!(turns.joined().await, "third", "it joins the running turn");
    turns.end(seq).await;
    assert_eq!(turns.deliver().await, seq);
    assert_eq!(turns.delivered().await, 1);
}

/// Several servers deliver the same prompt while turns end under them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn racing_deliveries_add_the_prompt_once() {
    let broker = Broker::start().await;
    for round in 0..12 {
        let turns = Turns::new(&broker, SessionLogLayout::Cohort).await;
        let first = turns.start("first").await;
        if round % 2 == 0 {
            turns.admit_to("first").await;
        }
        let deliveries = (0..6).map(|n| {
            let delivery = SessionDelivery::new(broker.client.clone(), 1);
            let target = turns.target.clone();
            async move {
                tokio::time::sleep(std::time::Duration::from_millis(n * round)).await;
                delivery.deliver_text(&target, ID, "feedback").await
            }
        });
        let turnover = async {
            turns.end(first).await;
            // Refused while a delivery's own turn runs.
            if let Ok(second) = turns.try_start("second").await {
                turns.end(second).await;
            }
        };
        let (raced, ()) = tokio::join!(futures_util::future::join_all(deliveries), turnover);
        let seq = turns.deliver().await;
        assert_eq!(turns.deliver().await, seq);
        for delivered in raced {
            match delivered {
                Ok(DeliveryOutcome::Enqueued { seq: told, .. }) => assert_eq!(told, seq),
                Ok(other) => panic!("the session exists: {other:?}"),
                // Another delivery or the turn's end got in between. The next try counts.
                Err(error) => {
                    let error = format!("{error:#}");
                    let expected = ["session busy", "late steering", "binding conflict"];
                    assert!(expected.iter().any(|e| error.contains(e)), "{error}");
                }
            }
        }
        assert_eq!(turns.delivered().await, 1, "round {round}");
    }
}
