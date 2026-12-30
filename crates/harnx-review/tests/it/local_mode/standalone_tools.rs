// SPDX-License-Identifier: MIT OR Apache-2.0

//! The `reviews` tools for one MCP client, on the file store of a running instance.

use super::{
    file_store,
    plan_api::{api, comment, comments, draft_basis, lines},
    tools::{linked_head, message, plan::link_token},
    wait::feedback,
    Local,
};
use crate::{nats_auth::fixture::AuthFixture, nats_reviews::fixture::selection};
use axum::http::{Method, StatusCode};
use clap::Parser;
use harnx_review::{
    auth::config::OAuthProvider,
    model::ReviewTarget,
    plan_source::PlanUrl,
    reviews::{
        cursor::cursor,
        model::ReviewAuthor,
        registrations::{Registration, Registrations, Route},
        ReviewPolicy,
    },
    tools::{ReviewTools, StandaloneDeps, StandaloneHost, WaitLinks},
    wait::WaitArgs,
};
use harnx_toolset::{ToolInvocation, ToolInvokeError, Toolset};
use serde_json::{json, Value};
use std::{path::Path, sync::Arc};
use tokio_util::sync::CancellationToken;

const EXE: &str = "/opt/harnx/harnx-review";
const PLAN: &str = "plan.md";

/// An instance with the tools of one client, `test-client`.
pub(super) struct Session {
    pub local: Local,
    tools: Arc<ReviewTools>,
}

impl Session {
    /// A new process whose client works in the fixture's directory.
    pub async fn start(f: &AuthFixture) -> Self {
        let local = file_store::start(f).await;
        let tools = open_tools(&local, f.git.root.path());
        Self { local, tools }
    }

    pub async fn call(&self, tool: &str, args: Value) -> Result<Value, ToolInvokeError> {
        call(&self.tools, tool, args).await
    }

    pub async fn link(&self) -> Value {
        let args = json!({"repo": "owner/repo", "head": "feature/name", "base": "main"});
        self.call("reviews_link", args).await.unwrap()
    }

    /// Links a plan of `paths`, and reads its page from then on.
    async fn link_plan(&self, paths: &[&str]) -> Value {
        let args = json!({"paths": paths});
        let linked = self.call("reviews_link_plan", args).await.unwrap();
        *self.local.plan_token.lock().unwrap() = Some(link_token(&linked));
        linked
    }

    async fn rows(&self, target: &ReviewTarget) -> Vec<Registration> {
        let files = self.local.runtime.file_store.as_ref().unwrap();
        let registrations = Registrations::open_files(files).unwrap();
        registrations.list_for(target).await.unwrap()
    }
}

fn open_tools(local: &Local, cwd: &Path) -> Arc<ReviewTools> {
    let deps = deps(local, cwd);
    deps.host.set_client("test-client");
    ReviewTools::open_standalone(deps).unwrap()
}

/// What the tools of a client working in `cwd` need. The client has no name yet.
pub(super) fn deps(local: &Local, cwd: &Path) -> StandaloneDeps {
    let runtime = &local.runtime;
    let files = runtime.file_store.clone().unwrap();
    let file_plans = runtime.file_plans.clone().unwrap();
    let plans = runtime.plans.clone();
    let access = runtime.access.clone();
    let host = StandaloneHost::new(cwd).unwrap();
    StandaloneDeps {
        service: runtime.service.clone(),
        store: runtime.store.clone(),
        access,
        plans,
        file_plans,
        plan_roots: runtime.plan_roots.clone().unwrap(),
        host,
        waits: WaitLinks {
            exe: EXE.into(),
            store_dir: files.root().to_owned(),
            url_base: local.base().parse().unwrap(),
            retention: ReviewPolicy::default().retention,
            max_file_bytes: 12_345,
        },
        files,
    }
}

async fn call(tools: &ReviewTools, tool: &str, args: Value) -> Result<Value, ToolInvokeError> {
    let invocation = ToolInvocation {
        tool: tool.to_owned(),
        args,
        context: Default::default(),
        cancel: CancellationToken::new(),
    };
    tools.invoke_with_context(invocation).await
}

/// What the `wait` command in a link result runs with.
pub(super) fn wait_args(linked: &Value) -> WaitArgs {
    let vector: Vec<String> = serde_json::from_value(linked["wait_args"].clone()).unwrap();
    assert_eq!(vector[..2], [EXE, "wait"]);
    let command = linked["wait_command"].as_str().unwrap();
    assert_eq!(shell_words::split(command).unwrap(), vector);
    WaitArgs::try_parse_from(&vector[1..]).unwrap()
}

pub(super) fn commit_target(linked: &Value) -> ReviewTarget {
    let (repo_id, head_sha) = linked_head(linked);
    ReviewTarget::Commit {
        repo_id,
        head_sha: head_sha.to_owned(),
    }
}

/// `reviews_reply` or `reviews_resolve` arguments for the only submitted comment, taken from
/// `reviews_feedback`.
async fn thread(session: &Session, linked: &Value) -> Value {
    let review = review_args(linked);
    let read = session.call("reviews_feedback", review.clone()).await;
    first_comment(review, &read.unwrap())
}

/// Arguments that name the linked review.
pub(super) fn review_args(linked: &Value) -> Value {
    json!({
        "repo_id": linked["repo"]["id"],
        "head_sha": linked["head_sha"],
        "generation": linked["generation"],
    })
}

/// `review` arguments that also name the first comment of a `reviews_feedback` result.
pub(super) fn first_comment(review: Value, read: &Value) -> Value {
    let comment = &read["comments"][0];
    let review = with(review, "comment_id", comment["id"].clone());
    with(review, "version", comment["version"].clone())
}

pub(super) fn with(mut args: Value, field: &str, value: Value) -> Value {
    args[field] = value;
    args
}

/// Writes a plan of two files into the fixture's directory.
fn write_plan(f: &AuthFixture) {
    std::fs::write(f.git.root.path().join(PLAN), "# Ship it\n\nGoals.\n").unwrap();
    std::fs::write(f.git.root.path().join("notes.md"), "One.\nTwo.\n").unwrap();
}

#[tokio::test]
async fn link_returns_a_cursor_and_a_wait_command() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let session = Session::start(&f).await;
    let linked = session.link().await;
    let base = session.local.base();
    assert!(linked["url"].as_str().unwrap().starts_with(&base));
    let target = commit_target(&linked);
    let stored = session.local.runtime.store.read(&target).await;
    let review = stored.unwrap().unwrap().review;
    assert_eq!(linked["generation"], review.generation);
    assert_eq!(linked["cursor"], cursor(&review));

    let args = wait_args(&linked);
    let (repo_id, head_sha) = linked_head(&linked);
    assert_eq!(args.repo_id, Some(repo_id));
    assert_eq!(args.head_sha.as_deref(), Some(head_sha));
    assert_eq!(args.plan_url, None);
    assert_eq!(args.since, Some(cursor(&review)));
    assert_eq!(args.store_dir, file_store::store_dir(&f));
    assert_eq!(args.url_base.as_str(), base);
    assert_eq!(args.max_file_bytes, 12_345);
}

/// Otherwise a session that links again would never see a submit it had missed.
#[tokio::test]
async fn a_link_to_a_submitted_review_waits_for_nothing() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let session = Session::start(&f).await;
    let first = session.link().await;
    let comparison = session.local.comment("missed").await;
    // A draft is not a submit.
    assert_eq!(session.link().await["wait_args"], first["wait_args"]);
    session.local.submit(&comparison).await;

    let linked = session.link().await;
    let args = wait_args(&linked);
    assert_eq!(args.since, None);
    let (text, found) = feedback(&args).await;
    assert!(text.contains("missed"), "{text}");
    assert_eq!(linked["cursor"], found);
    assert_ne!(linked["cursor"], first["cursor"]);
}

#[tokio::test]
async fn link_then_submit_then_wait_then_reply_and_resolve() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let session = Session::start(&f).await;
    let linked = session.link().await;
    let comparison = session.local.comment("please fix").await;
    session.local.submit(&comparison).await;
    let (text, _) = feedback(&wait_args(&linked)).await;
    assert!(text.contains("please fix"), "{text}");

    let mut args = thread(&session, &linked).await;
    for field in ["comment_id", "generation"] {
        assert!(text.contains(args[field].as_str().unwrap()), "{text}");
    }
    let reply = with(args.clone(), "body", json!("done"));
    let replied = session.call("reviews_reply", reply).await.unwrap();
    args["version"] = replied["version"].clone();
    session.call("reviews_resolve", args).await.unwrap();

    let store = &session.local.runtime.store;
    let stored = store.read(&commit_target(&linked)).await.unwrap().unwrap();
    let comment = &stored.review.comments[0];
    assert!(comment.completed);
    let author = ReviewAuthor::Machine {
        principal: format!("test-client.{}", std::process::id()),
    };
    assert_eq!(comment.replies[0].author, author);
}

#[tokio::test]
async fn a_restarted_server_keeps_its_links() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    write_plan(&f);
    let first = Session::start(&f).await;
    let linked = first.link().await;
    let comparison = first.local.comment("please fix").await;
    first.local.submit(&comparison).await;
    let plan = first.link_plan(&[PLAN]).await;
    drop(first);

    let second = Session::start(&f).await;
    let args = thread(&second, &linked).await;
    let reply = with(args, "body", json!("done"));
    let elsewhere = tempfile::tempdir().unwrap();
    let other = open_tools(&second.local, elsewhere.path());
    let refused = message(call(&other, "reviews_reply", reply.clone()).await);
    assert!(refused.starts_with("session_not_linked"), "{refused}");
    second.call("reviews_reply", reply).await.unwrap();
    let args = json!({"plan_url": plan["plan_url"], "generation": plan["generation"]});
    second.call("reviews_feedback", args).await.unwrap();
}

/// A wait command would name another path.
#[cfg(unix)]
#[tokio::test]
async fn paths_a_wait_command_cannot_name_are_refused_at_start() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let local = file_store::start(&f).await;
    let bad = Path::new(OsStr::from_bytes(b"/tmp/\xff"));
    let (mut exe, mut store) = (
        deps(&local, f.git.root.path()),
        deps(&local, f.git.root.path()),
    );
    exe.waits.exe = bad.into();
    store.waits.store_dir = bad.into();
    for (deps, name) in [(exe, "program"), (store, "--store-dir")] {
        let error = ReviewTools::open_standalone(deps).err().expect("refused");
        let error = format!("{error:#}");
        assert!(
            error.contains(name) && error.contains("not UTF-8"),
            "{error}"
        );
    }
}

#[tokio::test]
async fn link_plan_registers_paths_and_returns_a_wait_command() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    write_plan(&f);
    let session = Session::start(&f).await;
    let linked = session.link_plan(&[PLAN, "notes.md"]).await;
    let plan = PlanUrl::parse(linked["plan_url"].as_str().unwrap()).unwrap();
    let args = wait_args(&linked);
    assert_eq!(args.plan_url, Some(plan.to_string()));
    assert_eq!((args.repo_id, args.head_sha.as_ref()), (None, None));

    let (status, view) = session.local.get(&api(&plan, "")).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["items"].as_array().unwrap().len(), 2);
    let (generation, revision) = draft_basis(&view, plan.as_cid());
    assert_eq!(generation, linked["generation"]);
    let request = comment(&generation, plan.as_cid(), Some(revision), lines(3, 3));
    let review = post(&session.local, &api(&plan, "/comments"), request).await;
    let request = json!({
        "generation": generation,
        "expected_revision": review["revision"],
        "selected": selection(comments(&review)),
    });
    post(&session.local, &api(&plan, "/submit"), request).await;
    let (text, _) = feedback(&args).await;
    let body = comments(&review)[0]["body"].as_str().unwrap();
    assert!(text.contains(body) && text.contains("Goals."), "{text}");
}

async fn post(local: &Local, path: &str, request: Value) -> Value {
    let headers = local.write_headers();
    let (status, body) = local.send(Method::POST, path, &headers, request).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

#[tokio::test]
async fn link_plan_names_the_file_it_cannot_read() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    write_plan(&f);
    std::fs::write(f.git.root.path().join("binary.md"), [0xff, 0xfe]).unwrap();
    let session = Session::start(&f).await;
    for (path, expected) in [
        ("binary.md", "UTF-8"),
        ("missing.md", ""),
        (".", "not a regular file"),
        ("", "the path is empty"),
        ("../plan.md", "must not contain .."),
    ] {
        let args = json!({"paths": [PLAN, path]});
        let refused = message(session.call("reviews_link_plan", args).await);
        let reason = refused
            .strip_prefix(&format!("invalid_request: plan file {path}: "))
            .unwrap_or_else(|| panic!("{refused}"));
        assert!(!reason.is_empty() && reason.contains(expected), "{refused}");
    }
}

#[tokio::test]
async fn link_plan_refuses_files_outside_its_directories() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    write_plan(&f);
    let session = Session::start(&f).await;
    let elsewhere = tempfile::tempdir().unwrap();
    std::fs::write(elsewhere.path().join("there.md"), "x").unwrap();
    let outside = |name: &str| elsewhere.path().join(name).to_str().unwrap().to_owned();
    for path in [outside("there.md"), outside("missing.md")] {
        let args = json!({"paths": [PLAN, path]});
        let refused = message(session.call("reviews_link_plan", args).await);
        assert_eq!(refused, format!("invalid_request: plan file {path}: outside the directories plans may come from (the working directory and --plan-dir)"));
    }
}

#[tokio::test]
async fn link_plan_refuses_a_plan_url_here() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    write_plan(&f);
    let session = Session::start(&f).await;
    let plan_url = "cid:plan:files/0123/plan";
    for args in [
        json!({"plan_url": plan_url}),
        json!({"plan_url": plan_url, "paths": [PLAN]}),
    ] {
        let refused = message(session.call("reviews_link_plan", args).await);
        assert_eq!(refused, "invalid_request: give paths, the plan's files");
    }
}

#[tokio::test]
async fn a_link_records_a_waiting_route() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let session = Session::start(&f).await;
    let linked = session.link().await;
    let rows = session.rows(&commit_target(&linked)).await;
    let [row] = &rows[..] else {
        panic!("{rows:?}");
    };
    assert_eq!(row.route, Route::Wait);
    assert_eq!(row.cluster, "standalone");
    let comparison = session.local.comment("please fix").await;
    session.local.submit(&comparison).await;
}

/// Answering a review of a plan keeps the plan readable, even when nobody opens its page.
#[tokio::test]
async fn using_a_plan_review_renews_the_plan() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    write_plan(&f);
    let session = Session::start(&f).await;
    let linked = session.link_plan(&[PLAN]).await;
    file_store::age_plan_record(&f).await;
    let args = json!({"plan_url": linked["plan_url"], "generation": linked["generation"]});
    session.call("feedback", args).await.unwrap();
    file_store::assert_plan_record_renewed(&f).await;
}
