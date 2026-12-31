// SPDX-License-Identifier: MIT OR Apache-2.0

//! The gateway with a NATS user that may do only what the deployment guide lists.

use super::{
    super::{
        inbox::support::{until, Broker},
        sync::{
            handoff::{hand_off, HANDING_OFF},
            model::Answer,
            support::World,
        },
    },
    support::{reply_in, send_dm, thread, Service},
};
use crate::{fake_slack::FakeSlack, support::ConfigDir};
use async_nats::{
    jetstream::{self, stream},
    ConnectOptions,
};
use harnx_test_bins::{spawn_configured_nats_server, NatsServerHandle};
use std::{collections::BTreeSet, path::Path, time::Duration};

const CONFIG: &str = include_str!("../../data/nats-permissions.conf");
const USER: &str = "slack_gateway";
const PASSWORD: &str = "slack_gateway_test_password";

/// What the broker refused. Only its log says that, because harnx just logs the error it gets.
fn violations(log: &Path) -> Vec<String> {
    let log = std::fs::read_to_string(log).unwrap();
    let refused = log.lines().filter(|line| line.contains("Violation"));
    refused.map(str::to_owned).collect()
}

/// The broker's config, with a log of its own.
fn logging_to(log: &Path) -> String {
    format!("log_file: {:?}\n{CONFIG}", log.display().to_string())
}

/// Have the gateway use its login, and keep this many copies of what it stores.
fn log_in(config: &ConfigDir, url: &str, replicas: usize) {
    let cluster = format!("url: {url}\nuser: {USER}\npassword: {PASSWORD}\nreplicas: {replicas}\n");
    config.write("nats_servers/shared.yaml", &cluster);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_documented_permissions_are_enough() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("nats.log");
    let Some(world) = World::with_broker(logging_to(&log), HANDING_OFF).await else {
        return;
    };
    log_in(&world.config, world.broker.server.url(), 1);

    let first = Service::started(&world.slack).await;
    let pieces = ["piece "; 200];
    world.model.plan(Answer::live(&pieces));
    send_dm(&world.slack, 1, "go").await;
    world.talk_until_shown(1).await;
    first.stop().await;
    let second = Service::started(&world.slack).await;
    world.model.go_on(pieces.len() + 1);
    let reply = pieces.concat();
    world.wait_for_text_of(&thread(1), &[&reply]).await;

    world.model.plan(hand_off("next-session"));
    world.model.plan(Answer::whole("I have it."));
    reply_in(&world.slack, 1, "pass it on").await;
    until(
        "the new session answers in a thread of its own",
        async || {
            let threads = world.slack.own_threads();
            let texts = threads.first().map(|new| world.slack.thread_text(new));
            texts.is_some_and(|texts| texts.concat().ends_with("I have it."))
        },
    )
    .await;
    world.wait_until_done().await;
    second.stop().await;
    assert_eq!(violations(&log), [""; 0]);
}

/// Every request that reads from a stream, by its subject.
fn reads(stream: &str) -> [String; 9] {
    [
        "STREAM.MSG.GET.{}",
        "DIRECT.GET.{}",
        "DIRECT.GET.{}.a.subject",
        "CONSUMER.CREATE.{}",
        "CONSUMER.CREATE.{}.name",
        "CONSUMER.CREATE.{}.name.a.subject",
        "CONSUMER.DURABLE.CREATE.{}.name",
        "CONSUMER.MSG.NEXT.{}.name",
        "STREAM.SNAPSHOT.{}",
    ]
    .map(|request| format!("$JS.API.{}", request.replace("{}", stream)))
}

/// Every request that takes messages out of a stream, or the stream itself.
fn removals(stream: &str) -> [String; 3] {
    ["PURGE", "DELETE", "MSG.DELETE"].map(|request| format!("$JS.API.STREAM.{request}.{stream}"))
}

/// The streams that the config closes to the gateway, although it can't name those it may read.
fn closed_streams() -> BTreeSet<&'static str> {
    let named = CONFIG.split('"').filter_map(|subject| {
        let name = subject.strip_prefix("$JS.API.*.*.")?;
        (!name.contains(['.', '*'])).then_some(name)
    });
    named.collect()
}

/// Which of these subjects the broker let through.
async fn not_refused(subjects: &[String], log: &Path) -> Vec<String> {
    let mut left = subjects.to_vec();
    // The broker may still be writing its log.
    for _ in 0..50 {
        let violations = violations(log).concat();
        left.retain(|subject| !violations.contains(&format!("\"{subject}\"")));
        if left.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    left
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_the_gateway_does_not_need_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("nats.log");
    let Some(broker) = Broker::with_config(&logging_to(&log)).await else {
        return;
    };
    // A stream of somebody who has nothing to do with harnx, and one that everybody uses.
    let foreign = ["OTHERS", "KV_harnx_sessions"];
    for name in foreign {
        let config = stream::Config {
            name: name.into(),
            subjects: vec![format!("others.{name}")],
            ..Default::default()
        };
        broker.js.create_stream(config).await.unwrap();
        let stored = broker.js.publish(format!("others.{name}"), "kept".into());
        stored.await.unwrap().await.unwrap();
    }
    let closed = closed_streams();
    for name in ["KV_harnx_plans", "OBJ_harnx_attachments"] {
        assert!(closed.contains(name), "{name} is open");
    }
    // The gateway has to open the queue of prompts, but not to read it.
    let unread = closed.into_iter().chain(["WORK_NOTIFY_shared"]);
    let unread: Vec<_> = unread.collect();
    let kept = foreign.iter().chain(&unread);
    let mut refused: Vec<String> = kept.copied().flat_map(removals).collect();
    refused.extend(unread.iter().copied().flat_map(reads));
    let others = [
        "$JS.API.STREAM.UPDATE.OTHERS",
        "$JS.API.STREAM.UPDATE.KV_harnx_plans",
        "$JS.API.STREAM.NAMES",
        "$JS.API.STREAM.LIST",
        "$KV.harnx_plans.plan",
        "$O.harnx_attachments.M.name",
        "cluster.other.sessions.notify",
        "$JS.ACK.WORK_NOTIFY_shared.workers.1.1.1.1.0",
    ];
    refused.extend(others.map(str::to_owned));

    let login = ConnectOptions::with_user_and_password(USER.into(), PASSWORD.into());
    let client = login.connect(broker.server.url()).await.unwrap();
    for subject in &refused {
        // What the request says doesn't matter to the permissions.
        client.publish(subject.clone(), "{}".into()).await.unwrap();
    }
    client.flush().await.unwrap();
    assert_eq!(not_refused(&refused, &log).await, [""; 0]);
    for name in foreign {
        let stream = broker.js.get_stream(name).await.unwrap();
        assert_eq!(stream.cached_info().state.messages, 1);
    }
}

/// Three brokers, because one alone keeps only one copy.
struct Cluster {
    servers: Vec<NatsServerHandle>,
    logs: tempfile::TempDir,
}

impl Cluster {
    /// `None` when `nats-server` is missing.
    async fn start() -> Option<Self> {
        let mut started = Self::try_start().await;
        for _ in 0..2 {
            if started.is_err() {
                started = Self::try_start().await;
            }
        }
        started.unwrap()
    }

    /// Fails when somebody else takes one of the ports before the broker does.
    async fn try_start() -> anyhow::Result<Option<Self>> {
        let logs = tempfile::tempdir().unwrap();
        // Held together, so that they differ.
        let ports = [(); 3].map(|()| std::net::TcpListener::bind("127.0.0.1:0").unwrap());
        let ports = ports.map(|port| port.local_addr().unwrap().port());
        let routes = ports.map(|port| format!("\"nats://127.0.0.1:{port}\""));
        let routes = routes.join(", ");
        let mut servers = Vec::new();
        for port in ports {
            let log = logs.path().join(format!("{port}.log"));
            let config = format!(
                "server_name: n{port}\n\
                 cluster {{ name: permissions-{}, listen: \"127.0.0.1:{port}\", routes: [{routes}] }}\n{}",
                std::process::id(),
                logging_to(&log)
            );
            let Some(server) = spawn_configured_nats_server(&config).await? else {
                return Ok(None);
            };
            servers.push(server);
        }
        Ok(Some(Self { servers, logs }))
    }

    fn violations(&self) -> Vec<String> {
        let logs = std::fs::read_dir(self.logs.path()).unwrap();
        logs.flat_map(|log| violations(&log.unwrap().path()))
            .collect()
    }
}

/// Wait until the brokers of a cluster can keep three copies of something.
async fn wait_until_replicated(js: &jetstream::Context) {
    let config = stream::Config {
        name: "READY".into(),
        subjects: vec!["ready".into()],
        num_replicas: 3,
        ..Default::default()
    };
    until("the brokers work together", async || {
        let creating = js.create_stream(config.clone());
        let created = tokio::time::timeout(Duration::from_secs(1), creating).await;
        matches!(created, Ok(Ok(_)))
    })
    .await;
    js.delete_stream("READY").await.unwrap();
}

/// An operator raises `replicas` after a while.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_gateway_may_change_the_streams_it_opens() {
    let Some(cluster) = Cluster::start().await else {
        return;
    };
    let url = cluster.servers[0].url();
    let js = jetstream::new(async_nats::connect(url).await.unwrap());
    wait_until_replicated(&js).await;
    let config = ConfigDir::new();
    config.write("agents/helper.md", "Help.\n");
    config.write(
        "access.yaml",
        "rules:\n  - agents: [helper]\n    users: ['slack:T1:U1']\n",
    );
    let slack = FakeSlack::start().await;
    let streams = [
        "KV_harnx_slack",
        "KV_harnx_leases",
        "KV_harnx_sessions",
        "WORK_NOTIFY_shared",
    ];
    for replicas in [1, 3] {
        log_in(&config, url, replicas);
        let service = Service::started(&slack).await;
        send_dm(&slack, replicas, "go").await;
        for name in streams {
            until(&format!("{name} has {replicas} copies"), async || {
                let stream = js.get_stream(name).await;
                stream.is_ok_and(|stream| stream.cached_info().config.num_replicas == replicas)
            })
            .await;
        }
        service.stop().await;
    }
    assert_eq!(cluster.violations(), [""; 0]);
}
