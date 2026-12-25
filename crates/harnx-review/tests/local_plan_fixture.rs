// SPDX-License-Identifier: MIT OR Apache-2.0

#[path = "support/fixture_cli.rs"]
mod fixture_cli;

use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::Arc,
    time::Duration,
};

use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use harnx_blob_store::plans::{
    self, NoteDocument, NoteFrontMatter, PlanDocument, PlanFrontMatter, TaskDocument,
    TaskFrontMatter,
};
use harnx_core::cid_url::{CidUrl, PlanItem, SessionRef};
use harnx_nats_common::connect::NatsEndpoint;
use harnx_review::{
    config::{Limits, ServiceConfig, SourceMode},
    github::Endpoints,
    listener::Bounds,
    local::Identity,
    reviews::ReviewPolicy,
    runtime::{ModeSettings, Runtime, RuntimeSettings, StoreSettings},
    tools::{ReviewTools, ToolDeps},
};
use harnx_runtime::{
    config::LOCAL_CLUSTER_KEY,
    nats_lease::{LeaseRecord, NatsLeaseConfig},
    NatsSession, NatsSessionConfig, SessionActivationRoute, SessionInitializer,
};
use harnx_toolset::{
    SessionRef as ToolSessionRef, ToolInvocation, ToolInvocationContext, ToolInvokeError, Toolset,
};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;
use url::Url;

const TOKEN: &str = "fixture-service-token";
const HTML_ATTACHMENT: &[u8] = b"<!doctype html><html><head><title>Plan Mockup</title></head><body><h1>Plan HTML Mockup</h1><p id=\"mockup-text\">Interactive HTML mockup content</p><button id=\"mockup-action\" type=\"button\">Run mockup action</button><p id=\"mockup-status\">idle</p><script>document.getElementById('mockup-action').addEventListener('click',function(){document.getElementById('mockup-status').textContent='clicked';});</script></body></html>\n";
const WORKER_ID: &str = "local-e2e";
const SESSION_ID: &str = "ayLHiQ";
const AGENT_NAME: &str = "pantheon/daedalus";
const PLAN_SLUG: &str = "plan-review-e2e";

#[derive(Clone)]
struct ControlState {
    runtime: Arc<Runtime>,
    tools: Arc<ReviewTools>,
    kv: async_nats::jetstream::kv::Store,
    plan_url: String,
    task_url: CidUrl,
    session_storage_key: String,
}

fn main() -> ExitCode {
    fixture_cli::run_fixture("local_plan_fixture", run)
}

async fn serve_mock_github() -> anyhow::Result<(Url, tokio::task::JoinHandle<()>)> {
    let app = Router::new().route(
        "/user",
        get(|| async { Json(json!({ "id": 7, "login": "service-owner" })) }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = Url::parse(&format!("http://{}/", listener.local_addr()?))?;
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((url, handle))
}

struct SeededPlan {
    plan_url: String,
    task_url: CidUrl,
    note_url: CidUrl,
    html_url: CidUrl,
    kv: async_nats::jetstream::kv::Store,
}

fn plan_item_url(session: &SessionRef, item: PlanItem) -> CidUrl {
    CidUrl::Plan {
        session: session.clone(),
        slug: PLAN_SLUG.into(),
        item,
    }
}

async fn seed_plan(js: &async_nats::jetstream::Context) -> anyhow::Result<SeededPlan> {
    let session = SessionRef::new(Some(AGENT_NAME.into()), SESSION_ID.into())?;
    let index = plan_item_url(&session, PlanItem::Index);
    let task_url = plan_item_url(&session, PlanItem::Task("t1".into()));
    let note_url = plan_item_url(&session, PlanItem::Note("design".into()));

    let kv = harnx_blob_store::ensure_plans_bucket(js, 1).await?;
    let attachments = harnx_blob_store::create_or_open_attachments_bucket(js, 1).await?;
    let html_url =
        harnx_blob_store::media_cid_url(&session, &fixture_cli::sha256_hex(HTML_ATTACHMENT));
    harnx_blob_store::put_media(&attachments, &html_url, HTML_ATTACHMENT, "text/html").await?;

    let index_doc = plans::serialize_plan(&PlanDocument {
        front: PlanFrontMatter {
            id: PLAN_SLUG.into(),
            title: Some("Local Plan E2E".into()),
            created_at: "2026-01-01T00:00:00Z".into(),
            ..Default::default()
        },
        body: format!(
            "# Local Plan E2E\n\nOverview line one.\nOverview line two.\n\nMockup: [Plan HTML Mockup]({html_url})\n"
        ),
    })?;
    plans::create_document(&kv, &index, &index_doc).await?;

    let task_doc = plans::serialize_task(&TaskDocument {
        front: TaskFrontMatter {
            id: "t1".into(),
            title: "Build UI component".into(),
            summary: None,
            author: None,
            assignee: None,
            executor: None,
            tags: vec![],
            plan: index.to_string(),
            status: "open".into(),
            created_at: "2026-01-02T00:00:00Z".into(),
            updated_at: None,
            dependencies: vec![],
        },
        body: "Task line 1\nTask line 2\nTask line 3\n".into(),
    })?;
    plans::create_document(&kv, &task_url, &task_doc).await?;

    let note_doc = plans::serialize_note(&NoteDocument {
        front: NoteFrontMatter {
            id: "design".into(),
            summary: Some("Design decisions".into()),
            author: None,
            created_at: "2026-01-03T00:00:00Z".into(),
            updated_at: None,
        },
        body: "Design note line 1\n".into(),
    })?;
    plans::create_document(&kv, &note_url, &note_doc).await?;

    Ok(SeededPlan {
        plan_url: index.to_string(),
        task_url,
        note_url,
        html_url,
        kv,
    })
}

async fn create_leased_session(
    client: &async_nats::Client,
    js: &async_nats::jetstream::Context,
) -> anyhow::Result<String> {
    let session = NatsSession::new(
        NatsSessionConfig {
            cluster: LOCAL_CLUSTER_KEY.to_owned(),
            initializer: SessionInitializer::for_agent(
                harnx_runtime::nats_session_metadata::SessionAgentSource::Named {
                    name: AGENT_NAME.into(),
                },
                Default::default(),
            ),
            session_id: None,
            activation_route: SessionActivationRoute::WorkerTargeted {
                session_scope: LOCAL_CLUSTER_KEY.into(),
                worker_id: WORKER_ID.into(),
            },
        },
        client.clone(),
        js.clone(),
        harnx_core::abort::create_abort_signal(),
    )
    .await?;
    let storage_key = session.storage_key().to_owned();

    let lease_cfg = NatsLeaseConfig::default();
    let leases = js
        .create_key_value(async_nats::jetstream::kv::Config {
            bucket: lease_cfg.bucket.clone(),
            ..Default::default()
        })
        .await?;
    let record = LeaseRecord {
        execution_id: None,
        worker_id: WORKER_ID.to_owned(),
        generation: 1,
        acquired_at: chrono::Utc::now().to_rfc3339(),
        holder: None,
    };
    leases
        .put(
            lease_cfg.key_for_session(&storage_key),
            serde_json::to_vec(&record)?.into(),
        )
        .await?;

    Ok(storage_key)
}

fn local_service_config(cache_root: &Path, web_assets: PathBuf) -> anyhow::Result<ServiceConfig> {
    Ok(ServiceConfig {
        public_base: Url::parse("http://127.0.0.1/")?,
        cache_root: cache_root.to_path_buf(),
        source_mode: SourceMode::GithubOnly,
        local_repos: Vec::new(),
        local_root: None,
        web_assets: Some(web_assets),
        limits: Limits::default(),
        askpass: std::env::current_exe()?,
    })
}

async fn run(web_assets: PathBuf) -> anyhow::Result<()> {
    let root = fixture_cli::private_fixture_root()?;
    let broker = harnx_test_bins::spawn_nats_server()
        .await?
        .ok_or_else(|| anyhow::anyhow!("pinned nats-server required on PATH"))?;
    let nats_url = broker.url().to_owned();

    let (mock_origin, mock_server) = serve_mock_github().await?;
    let token_file = root.path().join("github-token");
    tokio::fs::write(&token_file, TOKEN).await?;

    let cache_base = root.path().join("cache");
    let settings = RuntimeSettings {
        addr: "127.0.0.1:0".parse()?,
        public_base: None,
        service: local_service_config(&cache_base, web_assets)?,
        store: StoreSettings::Nats(NatsEndpoint {
            url: nats_url,
            ..Default::default()
        }),
        policy: ReviewPolicy::default(),
        bounds: Bounds::default(),
        endpoints: Some(Endpoints::loopback_fixture(
            mock_origin.clone(),
            mock_origin,
        )?),
        mode: ModeSettings::Local {
            token_file: Some(token_file),
            probe_timeout: Duration::from_secs(10),
        },
        attachments: Default::default(),
    };

    let (runtime, listeners) = Runtime::start(settings).await?;
    anyhow::ensure!(
        matches!(
            runtime.access.local().expect("local mode").settled().await,
            Identity::Ready(_)
        ),
        "local identity probe did not settle Ready"
    );

    let servers = runtime.servers(listeners);
    let review_server = tokio::spawn(async move {
        let mut tasks = tokio::task::JoinSet::new();
        for server in servers {
            tasks.spawn(async move {
                let _ = axum::serve(server.listener, server.router).await;
            });
        }
        tasks.join_all().await;
    });

    let client = runtime.nats.clone().expect("nats store");
    let js = async_nats::jetstream::new(client.clone());
    let seeded = seed_plan(&js).await?;
    let session_storage_key = create_leased_session(&client, &js).await?;

    let tools = ReviewTools::open(ToolDeps {
        service: runtime.service.clone(),
        store: runtime.store.clone(),
        nats: client,
        replicas: 1,
        retention: Duration::from_secs(30 * 86400),
        access: runtime.access.clone(),
        session_cluster: None,
        plans: runtime.plans.clone(),
    })
    .await?;

    let control_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let control_addr: SocketAddr = control_listener.local_addr()?;
    let ready_json = json!({
        "base_url": format!("http://{}/", runtime.addr),
        "control_url": format!("http://{control_addr}"),
        "plan_url": seeded.plan_url,
        "task_url": seeded.task_url.to_string(),
        "note_url": seeded.note_url.to_string(),
        "html_attachment_url": seeded.html_url.to_string(),
    });

    let control_state = ControlState {
        runtime,
        tools,
        kv: seeded.kv,
        plan_url: seeded.plan_url,
        task_url: seeded.task_url,
        session_storage_key,
    };

    let control_app = Router::new()
        .route("/__fixture/health", get(control_health))
        .route("/__fixture/link-plan", post(control_link_plan))
        .route("/__fixture/reply", post(control_reply))
        .route("/__fixture/resolve", post(control_resolve))
        .route("/__fixture/update-task", post(control_update_task))
        .with_state(control_state);

    println!("READY {ready_json}");

    axum::serve(control_listener, control_app)
        .with_graceful_shutdown(fixture_cli::shutdown_signal())
        .await?;

    review_server.abort();
    mock_server.abort();
    drop(broker);
    Ok(())
}

fn invoke_context(storage_key: &str) -> ToolInvocationContext {
    ToolInvocationContext {
        invoking_session_id: Some(storage_key.to_owned()),
        invoking_session: Some(ToolSessionRef {
            agent: Some(AGENT_NAME.into()),
            session_id: SESSION_ID.into(),
        }),
        ..Default::default()
    }
}

async fn call_tool(state: &ControlState, tool: &str, args: Value) -> Response {
    match state
        .tools
        .invoke_with_context(ToolInvocation {
            tool: tool.to_owned(),
            args,
            context: invoke_context(&state.session_storage_key),
            cancel: CancellationToken::new(),
        })
        .await
    {
        Ok(value) => Json(value).into_response(),
        Err(ToolInvokeError::Recoverable(msg)) => {
            (StatusCode::BAD_REQUEST, Json(json!({ "error": msg }))).into_response()
        }
        Err(other) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("{other:?}") })),
        )
            .into_response(),
    }
}

async fn control_health(State(state): State<ControlState>) -> Json<Value> {
    Json(json!({
        "ok": true,
        "base_url": format!("http://{}/", state.runtime.addr),
        "plan_url": state.plan_url,
    }))
}

async fn control_link_plan(State(state): State<ControlState>) -> Response {
    call_tool(&state, "link_plan", json!({ "plan_url": state.plan_url })).await
}

#[derive(Deserialize)]
struct ReplyRequest {
    plan_url: Option<String>,
    comment_id: String,
    generation: String,
    version: u64,
    body: String,
}

async fn control_reply(
    State(state): State<ControlState>,
    Json(req): Json<ReplyRequest>,
) -> Response {
    call_tool(
        &state,
        "reply",
        json!({
            "plan_url": req.plan_url.unwrap_or_else(|| state.plan_url.clone()),
            "comment_id": req.comment_id,
            "generation": req.generation,
            "version": req.version,
            "body": req.body,
        }),
    )
    .await
}

#[derive(Deserialize)]
struct ResolveRequest {
    plan_url: Option<String>,
    comment_id: String,
    generation: String,
    version: u64,
    completed: Option<bool>,
}

async fn control_resolve(
    State(state): State<ControlState>,
    Json(req): Json<ResolveRequest>,
) -> Response {
    call_tool(
        &state,
        "resolve",
        json!({
            "plan_url": req.plan_url.unwrap_or_else(|| state.plan_url.clone()),
            "comment_id": req.comment_id,
            "generation": req.generation,
            "version": req.version,
            "completed": req.completed.unwrap_or(true),
        }),
    )
    .await
}

#[derive(Deserialize)]
struct UpdateTaskRequest {
    find: String,
    replace: String,
}

async fn control_update_task(
    State(state): State<ControlState>,
    Json(req): Json<UpdateTaskRequest>,
) -> Response {
    match plans::update_document(&state.kv, &state.task_url, |current| {
        Ok(current.replace(&req.find, &req.replace))
    })
    .await
    {
        Ok(updated) => Json(json!({ "revision": updated.revision })).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}
