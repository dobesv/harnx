// SPDX-License-Identifier: MIT OR Apache-2.0

//! harnx-review on a shared NATS account with only the permissions the deployment guide lists
//! (`tests/it/data/nats-permissions.conf`): OAuth-mode startup, tool registration and worker
//! discovery, `reviews_link_plan`, an attachment read, and Submit delivery into a cluster session.

use super::{
    instances,
    plan_api::{api, comment, href_path, item, lines, seed, Seeded},
    process::served::ServedTools,
    settings,
    tools::RETENTION,
};
use crate::nats_auth::fixture::{body, call, headers, mutation_headers, AuthFixture};
use axum::http::{Method, StatusCode};
use futures_util::StreamExt;
use harnx_core::{
    instance::{ServerScope, SHARED_SCOPE},
    session::SessionLogEntry,
};
use harnx_nats_common::connect::NatsConnection;
use harnx_review::{
    auth::{config::OAuthEndpoints, config::OAuthProvider, AuthOptions},
    github::Backend,
    runtime::{AttachmentSettings, Listeners, ModeSettings, OAuthSettings, Runtime},
    tools::{self, ReviewTools, ToolDeps},
};
use harnx_runtime::{
    nats_lease::{LeaseRecord, NatsLeaseConfig},
    nats_session_log::NatsSessionLog,
    nats_session_metadata::SessionAgentSource,
    NatsSession, NatsSessionConfig, SessionActivationRoute, SessionInitializer,
};
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;

const CONFIG: &str = include_str!("../data/nats-permissions.conf");
const CLUSTER: &str = "east";
/// harnx-review's tool server identity with HARNX_SERVER_PACKAGE and HARNX_SERVER_CONFIG unset;
/// the permission file grants exactly this one.
const IDENTITY: &str = "____reviews";

fn admin() -> async_nats::ConnectOptions {
    async_nats::ConnectOptions::with_user_and_password("admin".into(), "admin-test-password".into())
}

/// A session of `pantheon/atlas` on the shared cluster, leased to a worker, created the way a
/// harnx frontend does it (as the admin user).
async fn cluster_session(client: &async_nats::Client) -> String {
    let js = async_nats::jetstream::new(client.clone());
    let session = NatsSession::new(
        NatsSessionConfig {
            cluster: CLUSTER.to_owned(),
            initializer: SessionInitializer::for_agent(
                SessionAgentSource::Named {
                    name: "pantheon/atlas".into(),
                },
                Default::default(),
            ),
            session_id: None,
            activation_route: SessionActivationRoute::ClusterShared,
        },
        client.clone(),
        js.clone(),
        harnx_core::abort::create_abort_signal(),
    )
    .await
    .unwrap();
    let key = session.storage_key().to_owned();
    let config = NatsLeaseConfig::default();
    let leases = js
        .create_key_value(async_nats::jetstream::kv::Config {
            bucket: config.bucket.clone(),
            ..Default::default()
        })
        .await
        .unwrap();
    let record = LeaseRecord {
        execution_id: None,
        worker_id: "worker-a".to_owned(),
        generation: 1,
        acquired_at: chrono::Utc::now().to_rfc3339(),
        holder: None,
    };
    leases
        .put(
            config.key_for_session(&key),
            serde_json::to_vec(&record).unwrap().into(),
        )
        .await
        .unwrap();
    key
}

/// Waits for a review prompt in the session's log, read as the admin user.
async fn delivered_prompt(js: &async_nats::jetstream::Context, key: &str) -> String {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let events = NatsSessionLog::new(js.clone(), key)
                .load_events_latest_async()
                .await
                .unwrap();
            let prompt = events.into_iter().find_map(|(_, entry)| match entry {
                SessionLogEntry::Message {
                    id, role, content, ..
                } if role.is_user()
                    && id.as_deref().is_some_and(|id| id.starts_with("review-v1-")) =>
                {
                    Some(content.to_text())
                }
                _ => None,
            });
            if let Some(prompt) = prompt {
                return prompt;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the submit was delivered to the linked session")
}

/// OAuth-mode harnx-review on the restricted user: the broker maps a connection without
/// credentials to it.
async fn start_restricted(f: &AuthFixture) -> (Arc<Runtime>, Listeners) {
    let mut settings = settings(f, instances(f), None, Duration::from_secs(10));
    settings.public_base = Some(f.base.clone());
    settings.mode = ModeSettings::OAuth(Box::new(OAuthSettings {
        config: f.config(),
        backend: Backend::PatFile(f.git.root.path().join("token")),
        options: AuthOptions {
            endpoints: OAuthEndpoints::loopback_fixture(f.origin.clone()).unwrap(),
            ..Default::default()
        },
    }));
    settings.attachments = AttachmentSettings {
        base: Some("http://127.0.0.2:9/files/".parse().unwrap()),
        addr: Some("127.0.0.1:0".parse().unwrap()),
    };
    Runtime::start(settings).await.unwrap()
}

/// Registers and serves the `reviews` toolset in the shared scope, as harnx-review's main does.
async fn serve_tools(
    runtime: &Runtime,
    stop: CancellationToken,
) -> tokio::task::JoinHandle<anyhow::Result<()>> {
    let review_tools = ReviewTools::open(ToolDeps {
        service: runtime.service.clone(),
        store: runtime.store.clone(),
        nats: runtime.nats.clone().expect("nats store"),
        replicas: 1,
        retention: RETENTION,
        access: runtime.access.clone(),
        session_cluster: Some(CLUSTER.into()),
        plans: runtime.plans.clone(),
    })
    .await
    .unwrap();
    tokio::spawn(tools::serve(
        review_tools,
        NatsConnection {
            client: runtime.nats.clone().expect("nats store"),
            replicas: 1,
        },
        ServerScope::from_string(SHARED_SCOPE),
        stop,
    ))
}

/// A signed-in reviewer opens the plan with the link's token, fetches an attachment from the
/// attachment listener, comments on the task and submits.
async fn review_and_submit(f: &AuthFixture, runtime: &Runtime, s: &Seeded, linked: &Value) {
    let token = super::tools::plan::link_token(linked);
    let app = runtime.router();
    let cookie = f.login(&app, 7).await;
    let mut read = headers(&cookie);
    read.insert("x-review-token", token.parse().unwrap());
    let plan_api = |suffix: &str| format!("/review{}", api(&s.plan, suffix));
    let response = call(&app, Method::GET, &plan_api(""), &read, None).await;
    assert_eq!(response.status(), StatusCode::OK);
    let view = body(response).await;
    let files = runtime.attachment_router().expect("attachments are served");
    let href = href_path(&view, &s.html);
    let response = call(&files, Method::GET, &href, &Default::default(), None).await;
    assert_eq!(response.status(), StatusCode::OK);

    let csrf = AuthFixture::csrf(&app, &cookie).await;
    let mut write = mutation_headers(&cookie, &csrf);
    write.insert("x-review-token", token.parse().unwrap());
    let revision = item(&view, &s.task)["revision"].as_u64().unwrap();
    let request = comment(&linked["generation"], &s.task, Some(revision), lines(1, 1));
    let path = plan_api("/comments");
    let response = call(&app, Method::POST, &path, &write, Some(request)).await;
    let status = response.status();
    let review = body(response).await;
    assert_eq!(status, StatusCode::OK, "{review}");
    let selected: Vec<Value> = review["review"]["comments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| json!({"id": c["id"], "content_version": c["content_version"]}))
        .collect();
    let submit = json!({
        "generation": review["review"]["generation"],
        "expected_revision": review["revision"],
        "selected": selected,
    });
    let path = plan_api("/submit");
    let response = call(&app, Method::POST, &path, &write, Some(submit)).await;
    let status = response.status();
    let submitted = body(response).await;
    assert_eq!(status, StatusCode::OK, "{submitted}");
}

#[tokio::test]
async fn harnx_review_works_with_the_documented_nats_permissions() {
    let f = AuthFixture::with_nats_config(OAuthProvider::OAuthApp, CONFIG, admin()).await;
    let admin_client = admin().connect(f.nats_url()).await.unwrap();
    // Workers write plans and attachments; harnx-review only reads them.
    let s = seed(&f.js).await;
    let key = cluster_session(&admin_client).await;
    let (runtime, _listeners) = start_restricted(&f).await;
    let stop = CancellationToken::new();
    let server = serve_tools(&runtime, stop.clone()).await;

    // A worker finds the toolset in the registry and calls it.
    let scope = ServerScope::from_string(SHARED_SCOPE);
    let worker = ServedTools::registered(admin_client.clone(), scope).await;
    assert_eq!(worker.identity(), IDENTITY);
    let reply = worker
        .call(&key, "link_plan", json!({"plan_url": s.plan.to_string()}))
        .await;
    let linked: Value = reply.result.expect("reviews_link_plan succeeds");

    let mut notify = admin_client
        .subscribe(format!("cluster.{CLUSTER}.sessions.notify"))
        .await
        .unwrap();
    review_and_submit(&f, &runtime, &s, &linked).await;

    let prompt = delivered_prompt(&f.js, &key).await;
    assert!(prompt.contains("Please clarify."), "{prompt}");
    let woken = tokio::time::timeout(Duration::from_secs(10), notify.next())
        .await
        .expect("the session cluster was woken")
        .unwrap();
    assert!(String::from_utf8_lossy(&woken.payload).contains(&key));

    stop.cancel();
    server.await.unwrap().unwrap();
}

const GUIDE: &str = include_str!("../../../../../docs/deployment/review.md");

/// The subjects in the `<section>: { allow: [ ... ] }` list of a nats-server permissions map.
/// Every line in the list must be blank, a full-line `#` comment or one quoted subject with an
/// optional trailing comma; anything else fails the test instead of being skipped.
fn allow_list(text: &str, section: &str) -> Vec<String> {
    let start = text
        .find(&format!("{section}: {{"))
        .unwrap_or_else(|| panic!("no `{section}: {{` map"));
    let rest = &text[start..];
    let open = rest
        .find("allow: [")
        .unwrap_or_else(|| panic!("no `allow: [` list under {section}"));
    let mut subjects = Vec::new();
    for line in rest[open + "allow: [".len()..].lines().skip(1) {
        let line = line.trim();
        if line.starts_with(']') {
            return subjects;
        }
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let quoted = line.strip_suffix(',').unwrap_or(line);
        let subject = quoted
            .strip_prefix('"')
            .and_then(|quoted| quoted.strip_suffix('"'))
            .filter(|subject| !subject.is_empty() && !subject.contains(['"', ' ', '#']))
            .unwrap_or_else(|| panic!("unparseable line in {section} allow list: {line:?}"));
        subjects.push(subject.to_owned());
    }
    panic!("{section} allow list has no closing `]`");
}

/// The text block in the guide's `## NATS permissions` section, bounded by the next heading.
fn guide_block() -> &'static str {
    let start = GUIDE
        .find("## NATS permissions\n")
        .expect("the guide has a NATS permissions section");
    let section = &GUIDE[start + 1..];
    let section = &section[..section.find("\n## ").unwrap_or(section.len())];
    let open = section
        .find("```text\n")
        .expect("the NATS permissions section has a text block");
    let block = &section[open + "```text\n".len()..];
    &block[..block
        .find("\n```")
        .expect("the NATS permissions text block is closed")]
}

#[test]
fn documented_permissions_match_the_test_config() {
    for section in ["publish", "subscribe"] {
        let guide = allow_list(guide_block(), section);
        assert!(!guide.is_empty(), "no {section} entries in the guide");
        assert_eq!(
            guide,
            allow_list(CONFIG, section),
            "{section} allow lists differ"
        );
    }
}
