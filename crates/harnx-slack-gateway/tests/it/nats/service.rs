// SPDX-License-Identifier: MIT OR Apache-2.0

//! The whole gateway, with a real worker whose model does what the test says.

mod permissions;
#[cfg(unix)]
mod program;
mod support;
mod token;

use super::{
    inbox::support::{event, quick, until, Broker, Handler, Replica},
    prompt::support::Gateway,
    sync::{model::Answer, support::World},
};
use crate::fake_slack::{Acked, FakeAnswer, Hangup, LINK};
use async_nats::jetstream::{consumer::push, stream};
use harnx_slack_gateway::inbox::{Handled, Inbox, InboxTimings, CONSUMER, STREAM};
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use support::{send_dm, send_dm_once, thread, Metrics, Relay, Service};
use tokio::time::Instant;

/// How long a pod may take to stop, with some time to spare before Kubernetes kills it.
const SHUTDOWN_LIMIT: Duration = Duration::from_secs(25);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dm_gets_a_streamed_reply_end_to_end() {
    let Some(world) = World::start().await else {
        return;
    };
    let service = Service::started(&world.slack).await;
    let pieces: Vec<_> = (1..=200).map(|number| format!("{number} ")).collect();
    let pieces: Vec<_> = pieces.iter().map(String::as_str).collect();
    world.model.plan(Answer::live(&pieces));

    send_dm(&world.slack, 1, "count").await;
    world.talk_until_shown(1).await;
    assert_eq!(world.model.finished(), 0, "the text came after the end");
    world.model.go_on(pieces.len() + 1);
    world
        .wait_for_text_of(&thread(1), &[&pieces.concat()])
        .await;
    until("the sign ends", async || world.times_set("active") > 0).await;
    assert_eq!(world.statuses()[0], "processing");
    service.stop().await;
}

fn reply_to(prompt: &str) -> [String; 3] {
    [
        format!("This is about {prompt}. "),
        format!("There is more about {prompt}. "),
        format!("That was {prompt}."),
    ]
}

/// The gateway that stops has threads in the middle of a reply, and others arrive meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_gateways_share_the_work_and_one_can_stop() {
    const THREADS: usize = 20;
    let Some(world) = World::start().await else {
        return;
    };
    let metrics = Metrics::install();
    world.model.respond(|prompt| {
        let pieces = reply_to(prompt);
        Answer::live(&pieces.each_ref().map(String::as_str))
    });
    let steps = THREADS * (reply_to("").len() + 1);
    let leaving = Service::started(&world.slack).await;
    let staying = Service::started(&world.slack).await;
    let send = async |numbers: std::ops::Range<usize>| {
        for number in numbers {
            send_dm(&world.slack, number, &format!("topic {number}")).await;
        }
    };

    send(0..THREADS / 2).await;
    until("ten turns run", async || world.model.calls() == THREADS / 2).await;
    world.model.go_on(steps / 4);
    until("some threads show text", async || {
        let shown = (0..THREADS / 2).filter(|number| {
            let text = world.slack.thread_text(&thread(*number));
            !text.is_empty()
        });
        shown.count() >= THREADS / 4
    })
    .await;
    leaving.begin_shutdown();
    let begun = Instant::now();
    tokio::join!(send(THREADS / 2..THREADS), async {
        leaving.end().await.unwrap();
        assert!(begun.elapsed() < SHUTDOWN_LIMIT, "{:?}", begun.elapsed());
    });
    world.model.go_on(steps - steps / 4);

    for number in 0..THREADS {
        let reply = reply_to(&format!("topic {number}")).concat();
        world.wait_for_text_of(&thread(number), &[&reply]).await;
    }
    world.wait_until_done().await;
    assert_eq!(world.slack.overlapping_writes(), []);
    let taken_over = metrics.read()["harnx_slack_takeovers_total{}"];
    assert!(taken_over > 0.0, "the gateway that left had no threads");
    staying.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn not_ready_until_slack_says_hello() {
    let Some(gateway) = Gateway::start().await else {
        return;
    };
    let slack = &gateway.slack;
    slack.be_silent(true);
    let service = Service::start(slack);
    until("the gateway asks for connections", async || {
        slack.calls("apps.connections.open").len() == 2
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!service.readiness.is_ready());

    slack.be_silent(false);
    service.wait_until_ready(true).await;

    for _ in 0..2 {
        slack.fail_next(LINK, FakeAnswer::Status(503));
    }
    slack.hang_up(Hangup::Close);
    service.wait_until_ready(false).await;
    service.wait_until_ready(true).await;

    service.begin_shutdown();
    service.wait_until_ready(false).await;
    service.end().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn not_ready_while_nats_is_gone() {
    let Some(mut gateway) = Gateway::start().await else {
        return;
    };
    let service = Service::started(&gateway.slack).await;
    gateway.broker.server.kill().unwrap();
    gateway.broker.server.wait().unwrap();
    service.wait_until_ready(false).await;
    service.begin_shutdown();
    let stopped = tokio::time::timeout(SHUTDOWN_LIMIT, service.end()).await;
    stopped.expect("it takes too long to stop").unwrap();
}

/// Every label with all its values, as the documentation lists them.
const LABELS: [(&str, &[&str]); 3] = [
    (
        "result",
        &[
            "done",
            "retry",
            "given_up",
            "unreadable",
            "panicked",
            "not_stored",
        ],
    ),
    (
        "method",
        &[
            "agents.sessions.setStatus",
            "apps.connections.open",
            "auth.test",
            "chat.appendStream",
            "chat.postMessage",
            "chat.startStream",
            "chat.stopStream",
        ],
    ),
    (
        "kind",
        &[
            "rate_limited",
            "stream_ended",
            "stopped_by_user",
            "too_long",
            "thread_gone",
            "temporary",
            "refused",
        ],
    ),
];

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn metrics_have_no_ids_in_labels() {
    let Some(world) = World::start().await else {
        return;
    };
    let metrics = Metrics::install();
    let refused = FakeAnswer::Code("not_an_error_slack_documents");
    world.slack.fail_next("agents.sessions.setStatus", refused);
    world
        .slack
        .fail_next("auth.test", FakeAnswer::RateLimited(1));
    world
        .slack
        .fail_next("chat.startStream", FakeAnswer::RateLimited(1));
    let pieces = ["piece "; 200];
    world.model.plan(Answer::live(&pieces));
    let first = Service::started(&world.slack).await;
    let js = &world.harnx.js;
    let unreadable = js.publish("harnx.slack_events.D9.1700000000-000100", "{".into());
    unreadable.await.unwrap().await.unwrap();
    let stream = js.get_stream(STREAM).await.unwrap();
    let config = stream.cached_info().config.clone();
    let full = stream::Config {
        max_message_size: 1,
        ..config.clone()
    };
    js.update_stream(full).await.unwrap();
    assert_eq!(send_dm_once(&world.slack, 1, "go").await, Acked::No);
    js.update_stream(config).await.unwrap();
    send_dm(&world.slack, 1, "go").await;
    world.talk_until_shown(1).await;
    first.stop().await;
    let second = Service::started(&world.slack).await;
    world.model.go_on(pieces.len() + 1);
    world
        .wait_for_text_of(&thread(1), &[&pieces.concat()])
        .await;
    world.wait_until_done().await;
    second.stop().await;

    let read = metrics.read();
    for (series, value) in [
        ("harnx_slack_events_total{result=done}", 1.0),
        ("harnx_slack_events_total{result=unreadable}", 1.0),
        ("harnx_slack_events_total{result=not_stored}", 1.0),
        ("harnx_slack_event_age_seconds{}", 1.0),
        ("harnx_slack_events_waiting{}", 0.0),
        ("harnx_slack_threads_followed{}", 0.0),
        ("harnx_slack_takeovers_total{}", 1.0),
        (
            "harnx_slack_api_errors_total{method=agents.sessions.setStatus,kind=refused}",
            1.0,
        ),
        (
            "harnx_slack_api_errors_total{method=auth.test,kind=rate_limited}",
            1.0,
        ),
        (
            "harnx_slack_api_errors_total{method=chat.startStream,kind=rate_limited}",
            1.0,
        ),
    ] {
        assert_eq!(read.get(series), Some(&value), "{series} in {read:?}");
    }
    assert!(
        read["harnx_slack_output_delay_seconds{}"] >= 2.0,
        "{read:?}"
    );
    for series in read.keys() {
        let (_, labels) = series.trim_end_matches('}').split_once('{').unwrap();
        for label in labels.split(',').filter(|label| !label.is_empty()) {
            let (name, value) = label.split_once('=').unwrap();
            let known = LABELS.iter().find(|(known, _)| *known == name);
            let values = known
                .unwrap_or_else(|| panic!("{series} has a new label"))
                .1;
            assert!(values.contains(&value), "{series} has a new value");
        }
    }
}

#[tokio::test]
async fn messages_are_counted_by_what_came_of_them() {
    let Some(broker) = Broker::start().await else {
        return;
    };
    let metrics = Metrics::install();
    let timings = InboxTimings {
        last_attempt_age: Duration::from_secs(1),
        ..quick()
    };
    let inbox = broker.inbox(timings).await;
    for (thread, event_id) in (1..).zip(["good", "hopeless", "panics once"]) {
        inbox.save(&event(thread, event_id)).await.unwrap();
    }
    let panicked = AtomicBool::new(false);
    let handler = Handler::new(move |event| {
        let panics = event.event_id == "panics once" && !panicked.swap(true, Ordering::SeqCst);
        async move {
            assert!(!panics, "a bug");
            match event.event_id.as_str() {
                "hopeless" => Handled::Retry,
                _ => Handled::Done,
            }
        }
    });
    let replica = Replica::start(inbox, handler);
    broker.wait_until_empty().await;
    replica.stop().await;

    let read = metrics.read();
    for (series, value) in [
        ("harnx_slack_events_total{result=done}", 2.0),
        ("harnx_slack_events_total{result=given_up}", 1.0),
        ("harnx_slack_events_total{result=panicked}", 1.0),
        ("harnx_slack_event_age_seconds{}", 3.0),
    ] {
        assert_eq!(read.get(series), Some(&value), "{series} in {read:?}");
    }
    assert!(
        read["harnx_slack_events_total{result=retry}"] >= 1.0,
        "{read:?}"
    );
}

/// A handler and a thread both wait for a Slack that says nothing, and then NATS falls silent too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_is_in_time_when_nobody_answers() {
    let Some(world) = World::start().await else {
        return;
    };
    let server = world.broker.server.url().trim_start_matches("nats://");
    let relay = Relay::start(server.into()).await;
    let url = format!("nats://{}", relay.address);
    world.config.write_cluster("shared", &url);
    let service = Service::started(&world.slack).await;

    world.model.plan(Answer::live(&["piece "; 200]));
    send_dm(&world.slack, 1, "go").await;
    world.talk_until_shown(1).await;
    let appended = world.slack.calls("chat.appendStream").len();
    world.slack.fail_next("chat.appendStream", FakeAnswer::Hang);
    world.model.go();
    until("a thread waits for Slack", async || {
        world.slack.calls("chat.appendStream").len() > appended
    })
    .await;
    let hang = FakeAnswer::Hang;
    world.slack.fail_next("chat.postMessage", hang);
    send_dm(&world.slack, 2, "harnx/missing: hello").await;
    until("a handler waits for Slack", async || {
        !world.slack.calls("chat.postMessage").is_empty()
    })
    .await;

    relay.freeze();
    let begun = Instant::now();
    service.stop().await;
    assert!(begun.elapsed() < SHUTDOWN_LIMIT, "{:?}", begun.elapsed());
}

/// The inbox can't use a consumer that somebody else created under its name.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_part_that_fails_stops_the_gateway() {
    let Some(gateway) = Gateway::start().await else {
        return;
    };
    let js = &gateway.harnx.js;
    Inbox::open(js, 1).await.unwrap();
    let stream: stream::Stream = js.get_stream(STREAM).await.unwrap();
    let foreign = push::Config {
        durable_name: Some(CONSUMER.into()),
        deliver_subject: "somewhere.else".into(),
        ..Default::default()
    };
    stream.create_consumer(foreign).await.unwrap();

    let service = Service::start(&gateway.slack);
    let readiness = service.readiness.clone();
    let ended = tokio::time::timeout(Duration::from_secs(60), service.end()).await;
    let ended = ended.expect("the gateway goes on without a part");
    let error = format!("{:#}", ended.unwrap_err());
    assert!(error.contains(CONSUMER), "{error}");
    assert!(!readiness.is_ready());
    until("the connections are closed", async || {
        gateway.slack.connections().0 == 0
    })
    .await;
}
