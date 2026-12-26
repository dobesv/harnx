// SPDX-License-Identifier: MIT OR Apache-2.0

//! The review tools as an MCP client sees them, over an in-memory transport.

use super::{
    file_store,
    standalone_tools::{commit_target, deps, first_comment, review_args, wait_args, with},
    wait::feedback,
    Local,
};
use crate::nats_auth::fixture::AuthFixture;
use clap::Parser;
use harnx_review::{
    auth::config::OAuthProvider,
    plan_source::PlanRoots,
    reviews::{model::ReviewAuthor, registrations::Registrations},
    tools::{serve_mcp, ReviewTools, StandaloneDeps},
    wait::WaitArgs,
};
use rmcp::{
    model::{CallToolRequestParams, ClientCapabilities, ClientConfig, Implementation},
    service::RunningService,
    RoleClient, ServiceExt,
};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

const CLIENT: &str = "claude-code";

/// An instance serving one connected MCP client that works in the fixture's directory.
struct Connected {
    local: Local,
    client: RunningService<RoleClient, ClientConfig>,
    server: JoinHandle<anyhow::Result<()>>,
    stop: CancellationToken,
}

impl Connected {
    async fn start(f: &AuthFixture) -> Self {
        let local = file_store::start(f).await;
        let deps = deps(&local, f.git.root.path());
        Self::with_deps(local, deps).await
    }

    async fn with_deps(local: Local, deps: StandaloneDeps) -> Self {
        let host = deps.host.clone();
        let tools = ReviewTools::open_standalone(deps).unwrap();
        let (client, server) = tokio::io::duplex(64 * 1024);
        let stop = CancellationToken::new();
        let server = tokio::spawn(serve_mcp(tools, host, server, stop.clone()));
        let config = ClientConfig::new(
            ClientCapabilities::default(),
            Implementation::new(CLIENT, "1.0.0"),
        );
        Self {
            local,
            client: config.serve(client).await.unwrap(),
            server,
            stop,
        }
    }

    /// The JSON a successful tool call returns as text.
    async fn call(&self, tool: &'static str, args: Value) -> Value {
        let args = args.as_object().unwrap().clone();
        let request = CallToolRequestParams::new(tool).with_arguments(args);
        let result = self.client.call_tool(request).await.unwrap();
        let text = &result.content[0].as_text().unwrap().text;
        assert_ne!(result.is_error, Some(true), "{text}");
        serde_json::from_str(text).unwrap()
    }

    async fn link(&self) -> Value {
        self.call("reviews_link", link_args()).await
    }

    /// Adds a comment to the linked review and submits it.
    async fn submit(&self, text: &str) {
        let comparison = self.local.comment(text).await;
        self.local.submit(&comparison).await;
    }
}

fn link_args() -> Value {
    json!({"repo": "owner/repo", "head": "feature/name", "base": "main"})
}

async fn ended(server: JoinHandle<anyhow::Result<()>>) {
    let result = tokio::time::timeout(Duration::from_secs(10), server).await;
    result.expect("serving ends").unwrap().unwrap();
}

#[tokio::test]
async fn an_mcp_client_lists_the_five_tools() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let connected = Connected::start(&f).await;
    let tools = connected.client.list_all_tools().await.unwrap();
    let mut names: Vec<_> = tools.iter().map(|tool| tool.name.as_ref()).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "reviews_feedback",
            "reviews_link",
            "reviews_link_plan",
            "reviews_reply",
            "reviews_resolve",
        ]
    );
}

#[tokio::test]
async fn an_mcp_client_links_and_gets_a_wait_command() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let connected = Connected::start(&f).await;
    let linked = connected.link().await;
    connected.submit("please fix").await;
    let (text, _) = feedback(&wait_args(&linked)).await;
    assert!(text.contains("please fix"), "{text}");
}

/// A session's links are found by a key made from the client's name, so the name has to be known
/// before the first call.
#[tokio::test]
async fn the_client_name_becomes_the_reply_author() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let connected = Connected::start(&f).await;
    let linked = connected.link().await;
    connected.submit("please fix").await;
    let review = review_args(&linked);
    let read = connected.call("reviews_feedback", review.clone()).await;
    let reply = with(first_comment(review, &read), "body", json!("done"));
    connected.call("reviews_reply", reply).await;

    let target = commit_target(&linked);
    let runtime = &connected.local.runtime;
    let stored = runtime.store.read(&target).await.unwrap().unwrap();
    let ReviewAuthor::Machine { principal } = &stored.review.comments[0].replies[0].author else {
        panic!("{stored:?}");
    };
    assert!(principal.starts_with("claude-code."), "{principal}");

    // A session known to have that name links under the same key, so it adds no row.
    let named = deps(&connected.local, f.git.root.path());
    named.host.set_client(CLIENT);
    let named = ReviewTools::open_standalone(named).unwrap();
    let invocation = harnx_toolset::ToolInvocation {
        tool: "reviews_link".to_owned(),
        args: link_args(),
        context: Default::default(),
        cancel: CancellationToken::new(),
    };
    harnx_toolset::Toolset::invoke_with_context(&*named, invocation)
        .await
        .unwrap();
    let rows = Registrations::open_files(runtime.file_store.as_ref().unwrap()).unwrap();
    let rows = rows.list_for(&target).await.unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].agent.as_deref(), Some(CLIENT));
}

/// What `--mcp-stdio` serves with: the command must reach this very instance's store and page.
#[tokio::test]
async fn a_wait_command_names_the_running_instance() {
    const RETENTION: Duration = Duration::from_secs(4321);
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    std::fs::write(f.git.root.path().join("plan.md"), "# Ship it\n").unwrap();
    let plan_dir = tempfile::tempdir().unwrap();
    let note = plan_dir.path().join("note.md");
    std::fs::write(&note, "One.\n").unwrap();
    let plan_dirs = [plan_dir.path().to_owned()];
    let cwd = f.git.root.path();
    let roots = PlanRoots::open(cwd, &plan_dirs).unwrap();
    let local = file_store::start_within(&f, roots).await;
    let deps = local.runtime.standalone_deps(cwd, RETENTION);
    let connected = Connected::with_deps(local, deps.unwrap()).await;
    let args = json!({"paths": ["plan.md", note]});
    let linked = connected.call("reviews_link_plan", args).await;

    let vector: Vec<String> = serde_json::from_value(linked["wait_args"].clone()).unwrap();
    let exe = std::env::current_exe().unwrap();
    assert_eq!(vector[0], exe.to_str().unwrap());
    let args = WaitArgs::try_parse_from(&vector[1..]).unwrap();
    assert!(args.store_dir.is_absolute());
    assert_eq!(args.store_dir, file_store::store_dir(&f));
    assert_eq!(args.url_base.as_str(), connected.local.base());
    assert_eq!(args.plan_url.as_deref(), linked["plan_url"].as_str());
    assert_eq!(args.retention_seconds, RETENTION.as_secs());
    let limits = &connected.local.runtime.service.cache.config().limits;
    assert_eq!(args.max_file_bytes, limits.max_file_bytes);
}

#[tokio::test]
async fn serving_ends_when_the_client_disconnects() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let connected = Connected::start(&f).await;
    drop(connected.client);
    ended(connected.server).await;
}

#[tokio::test]
async fn serving_ends_when_it_is_stopped() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let connected = Connected::start(&f).await;
    connected.stop.cancel();
    ended(connected.server).await;
}

/// Such a client is not a failure: a harness may start the server and close it again.
#[tokio::test]
async fn a_client_that_never_initializes_ends_serving() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let local = file_store::start(&f).await;
    let deps = deps(&local, f.git.root.path());
    let host = deps.host.clone();
    let tools = ReviewTools::open_standalone(deps).unwrap();
    let (client, server) = tokio::io::duplex(1024);
    let server = tokio::spawn(serve_mcp(tools, host, server, CancellationToken::new()));
    drop(client);
    ended(server).await;
}

#[tokio::test]
async fn a_client_that_leaves_before_the_initialize_reply_ends_serving() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let local = file_store::start(&f).await;
    let deps = deps(&local, f.git.root.path());
    let host = deps.host.clone();
    let tools = ReviewTools::open_standalone(deps).unwrap();
    let initialize = br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"claude-code","version":"1.0.0"}}}
"#;
    let (gone, replies) = tokio::io::duplex(1024);
    drop(gone);
    let transport = (&initialize[..], replies);
    let server = tokio::spawn(serve_mcp(tools, host, transport, CancellationToken::new()));
    ended(server).await;
}
