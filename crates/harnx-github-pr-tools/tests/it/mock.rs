// SPDX-License-Identifier: MIT OR Apache-2.0

//! A loopback GitHub stand-in serving one or more pull requests from an editable
//! `World`, with ETags, `304`s and `page`/`per_page` paging. Every request is recorded;
//! a test hook can answer any request first.

use axum::{
    body::Body,
    extract::{Request, State},
    http::{HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
    Router,
};
use harnx_github::{ApiBase, Backend, ClientOptions, Github, Secret};
use harnx_github_pr_tools::watch::{
    watch_client_options, Fetcher, ManualClock, RateLimitPolicy, DEFAULT_MIN_REMAINING,
};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

pub const PREFIX: &str = "/api/v3/";
pub const SHA: &str = "abc1234def5678abc1234def5678abc1234def56";

#[derive(Clone, Debug)]
pub struct Hit {
    pub method: Method,
    pub path: String,
    pub query: String,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

impl Hit {
    /// The path below the API prefix, without the query.
    pub fn route(&self) -> &str {
        self.path.strip_prefix(PREFIX).unwrap_or(&self.path)
    }

    /// The request body as JSON (`Null` when empty or not JSON).
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
}

/// A numeric query parameter of a recorded request.
pub fn param(hit: &Hit, name: &str) -> Option<usize> {
    hit.query
        .split('&')
        .find_map(|pair| pair.strip_prefix(&format!("{name}=")))
        .and_then(|value| value.parse().ok())
}

/// A query parameter of a recorded request, percent-decoded.
pub fn query_value(hit: &Hit, name: &str) -> Option<String> {
    url::form_urlencoded::parse(hit.query.as_bytes())
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
}

/// One repository's pull request #7 and its lists.
#[derive(Clone, Debug)]
pub struct Pr {
    pub pull: Value,
    /// Keyed by route tail: `check-runs`, `statuses`, `issue-comments`,
    /// `review-comments`, `reviews`, `files`.
    pub lists: HashMap<&'static str, Vec<Value>>,
    /// What `GET pulls/7` with the diff media type answers; `None` is GitHub's 406.
    pub diff: Option<String>,
}

impl Pr {
    pub fn open(owner: &str, repo: &str) -> Self {
        Self {
            pull: json!({
                "number": 7,
                "html_url": format!("https://github.com/{owner}/{repo}/pull/7"),
                "state": "open",
                "merged": false,
                "updated_at": "2026-01-01T00:00:00Z",
                "mergeable": true,
                "head": {"sha": SHA},
                "base": {"repo": {"id": 99, "name": repo, "owner": {"login": owner}}},
            }),
            lists: [
                "check-runs",
                "statuses",
                "issue-comments",
                "review-comments",
                "reviews",
                "files",
            ]
            .into_iter()
            .map(|kind| (kind, Vec::new()))
            .collect(),
            diff: None,
        }
    }

    pub fn push(&mut self, kind: &'static str, item: Value) {
        self.lists.entry(kind).or_default().push(item);
    }
}

pub fn comment(id: u64, body: &str) -> Value {
    json!({
        "id": id,
        "html_url": format!("https://github.com/o/r/pull/7#issuecomment-{id}"),
        "body": body,
        "user": {"login": "bob"},
        "updated_at": "2026-01-01T00:00:00Z",
    })
}

/// Pull requests by `owner/repo`, and installations by `owner/repo` for App mode.
#[derive(Default)]
pub struct World {
    pub prs: HashMap<String, Pr>,
    pub installations: HashMap<String, u64>,
    /// Lifetime of minted tokens, in seconds (0: an hour).
    pub token_seconds: i64,
    pub mints: usize,
    /// Sent as `x-ratelimit-remaining` (with a reset an hour out) on every response.
    pub rate_remaining: Option<u64>,
    /// Open pull requests by `head` filter (`owner:branch`), for branch lookups. A
    /// lookup with `base` gets only those whose `base.ref` matches.
    pub open_by_head: HashMap<String, Vec<Value>>,
    /// The login `GET /user` returns; unset answers 403 like an App installation token.
    pub login: Option<String>,
}

type Hook = Box<dyn Fn(&Hit) -> Option<Response> + Send + Sync>;

struct MockState {
    hits: Mutex<Vec<Hit>>,
    world: Arc<Mutex<World>>,
    hook: Hook,
}

async fn record(State(state): State<Arc<MockState>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let body = axum::body::to_bytes(body, usize::MAX)
        .await
        .map(|bytes| bytes.to_vec())
        .unwrap_or_default();
    let hit = Hit {
        method: parts.method,
        path: parts.uri.path().to_owned(),
        query: parts.uri.query().unwrap_or_default().to_owned(),
        headers: parts.headers,
        body,
    };
    state.hits.lock().unwrap().push(hit.clone());
    if let Some(response) = (state.hook)(&hit) {
        return response;
    }
    let mut world = state.world.lock().unwrap();
    let mut response = serve(&mut world, &hit);
    if let Some(remaining) = world.rate_remaining {
        let reset = chrono::Utc::now().timestamp() + 3600;
        let headers = response.headers_mut();
        headers.insert("x-ratelimit-remaining", remaining.into());
        headers.insert("x-ratelimit-reset", reset.into());
    }
    response
}

pub struct Mock {
    state: Arc<MockState>,
    pub world: Arc<Mutex<World>>,
    pub origin: String,
    key: std::path::PathBuf,
    _root: tempfile::TempDir,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Mock {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Mock {
    pub async fn start(world: World) -> Self {
        Self::with_hook(world, |_| None).await
    }

    pub async fn with_hook(
        world: World,
        hook: impl Fn(&Hit) -> Option<Response> + Send + Sync + 'static,
    ) -> Self {
        let root = tempfile::tempdir().unwrap();
        let key = root.path().join("app-key.pem");
        tokio::fs::write(&key, include_bytes!("data/app-test-key.pem"))
            .await
            .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let world = Arc::new(Mutex::new(world));
        let state = Arc::new(MockState {
            hits: Mutex::default(),
            world: world.clone(),
            hook: Box::new(hook),
        });
        let router = Router::new().fallback(record).with_state(state.clone());
        let server = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        Self {
            state,
            world,
            origin,
            key,
            _root: root,
            server,
        }
    }

    pub fn hits(&self) -> Vec<Hit> {
        self.state.hits.lock().unwrap().clone()
    }

    pub fn clear(&self) {
        self.state.hits.lock().unwrap().clear();
    }

    pub fn api(&self) -> ApiBase {
        ApiBase::from_url_str(&format!("{}{PREFIX}", self.origin)).unwrap()
    }

    pub fn app_backend(&self) -> Backend {
        Backend::App {
            app_id: "1".into(),
            installation_id: None,
            private_key_file: self.key.clone(),
        }
    }

    pub fn world(&self) -> std::sync::MutexGuard<'_, World> {
        self.world.lock().unwrap()
    }
}

pub fn pat_backend() -> Backend {
    Backend::Pat(Some(Secret::new("ghp_test".into()).unwrap()))
}

/// A watcher (fetcher, policy, clock) on `backend` against `mock`.
pub struct Watcher {
    pub fetcher: Fetcher,
    pub clock: Arc<ManualClock>,
}

pub fn watcher(mock: &Mock, backend: Backend) -> Watcher {
    let clock = Arc::new(ManualClock::starting_at(chrono::Utc::now()));
    let policy = Arc::new(RateLimitPolicy::new(clock.clone(), DEFAULT_MIN_REMAINING));
    let github =
        Arc::new(Github::new(backend, watch_client_options(mock.api(), policy.clone())).unwrap());
    Watcher {
        fetcher: Fetcher::new(github, policy),
        clock,
    }
}

/// Client options a review-style client would use against `mock`.
pub fn review_options(mock: &Mock) -> ClientOptions {
    ClientOptions {
        api: mock.api(),
        ..ClientOptions::default()
    }
}

/// A 200 whose body never arrives, to hold a request open.
pub fn stalled() -> Response {
    let body = futures_util::stream::pending::<Result<axum::body::Bytes, std::io::Error>>();
    reply(StatusCode::OK, &[], Body::from_stream(body))
}

pub fn reply(status: StatusCode, headers: &[(&str, &str)], body: impl Into<Body>) -> Response {
    let mut response = (status, body.into()).into_response();
    for (name, value) in headers {
        response.headers_mut().insert(
            name.parse::<axum::http::HeaderName>().unwrap(),
            value.parse().unwrap(),
        );
    }
    response
}

/// A JSON response with a content ETag; `304` when the request already has it.
pub fn conditional(hit: &Hit, value: &Value, extra: &[(&str, &str)]) -> Response {
    let body = value.to_string();
    let etag = format!("\"{}\"", harnx_core::crypto::sha256(&body));
    let mut headers = vec![
        ("etag", etag.as_str()),
        ("content-type", "application/json"),
    ];
    headers.extend_from_slice(extra);
    let matches = hit
        .headers
        .get("if-none-match")
        .is_some_and(|value| value.as_bytes() == etag.as_bytes());
    if matches {
        reply(StatusCode::NOT_MODIFIED, &headers, Body::empty())
    } else {
        reply(StatusCode::OK, &headers, body)
    }
}

fn serve(world: &mut World, hit: &Hit) -> Response {
    let parts: Vec<&str> = hit.route().split('/').collect();
    match parts.as_slice() {
        ["app", "installations", id, "access_tokens"] => {
            world.mints += 1;
            let seconds = match world.token_seconds {
                0 => 3600,
                seconds => seconds,
            };
            let expires = chrono::Utc::now() + chrono::Duration::seconds(seconds);
            reply(
                StatusCode::CREATED,
                &[("content-type", "application/json")],
                json!({"token": format!("ghs_{id}_{}", world.mints), "expires_at": expires.to_rfc3339()})
                    .to_string(),
            )
        }
        ["user"] => match &world.login {
            Some(login) => conditional(hit, &json!({ "login": login }), &[]),
            None => reply(StatusCode::FORBIDDEN, &[], "{}"),
        },
        ["repos", owner, repo, rest @ ..] if hit.method != Method::GET => {
            match world.prs.get_mut(&format!("{owner}/{repo}")) {
                Some(pr) => write(hit, pr, rest),
                None => reply(StatusCode::NOT_FOUND, &[], "{}"),
            }
        }
        ["repos", owner, repo, rest @ ..] => {
            let name = format!("{owner}/{repo}");
            let installation = world.installations.get(&name).copied();
            let Some(pr) = world.prs.get(&name) else {
                return reply(StatusCode::NOT_FOUND, &[], "{}");
            };
            match rest {
                [] => conditional(
                    hit,
                    &json!({ "full_name": name, "name": repo, "owner": { "login": owner } }),
                    &[],
                ),
                ["installation"] => match installation {
                    Some(id) => conditional(hit, &json!({ "id": id }), &[]),
                    None => reply(StatusCode::NOT_FOUND, &[], "{}"),
                },
                ["pulls"] => {
                    let head = query_value(hit, "head").unwrap_or_default();
                    let base = query_value(hit, "base");
                    // Pulls without a state are open; a closed one only shows up when the
                    // caller asks for more than open pulls.
                    let state = query_value(hit, "state").unwrap_or_else(|| "open".into());
                    let open = world
                        .open_by_head
                        .get(&head)
                        .into_iter()
                        .flatten()
                        .filter(|pull| {
                            state == "all" || pull["state"].as_str().unwrap_or("open") == state
                        })
                        .filter(|pull| {
                            base.as_deref()
                                .is_none_or(|base| pull["base"]["ref"].as_str() == Some(base))
                        })
                        .cloned()
                        .collect();
                    conditional(hit, &Value::Array(open), &[])
                }
                ["pulls", "7"] if wants_diff(hit) => match &pr.diff {
                    Some(diff) => reply(
                        StatusCode::OK,
                        &[("content-type", "text/plain; charset=utf-8")],
                        diff.clone(),
                    ),
                    None => reply(StatusCode::NOT_ACCEPTABLE, &[], "{}"),
                },
                ["pulls", "7"] => conditional(hit, &pr.pull, &[]),
                ["pulls", "7", "files"] => page(hit, pr, "files"),
                ["commits", _] if accepts(hit, "application/vnd.github.sha") => reply(
                    StatusCode::OK,
                    &[("content-type", "application/vnd.github.sha")],
                    pr.pull["head"]["sha"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                ),
                ["commits", _, "status"] => page(hit, pr, "status"),
                ["commits", _, "check-runs"] => page(hit, pr, "check-runs"),
                ["commits", _, "statuses"] => page(hit, pr, "statuses"),
                ["issues", "7", "comments"] => page(hit, pr, "issue-comments"),
                ["pulls", "7", "comments"] => page(hit, pr, "review-comments"),
                ["pulls", "7", "reviews"] => page(hit, pr, "reviews"),
                // No `artifacts` list is GitHub's 404 for a repository outside the preview.
                ["pulls", "7", "artifacts"] if pr.lists.contains_key("artifacts") => {
                    page(hit, pr, "artifacts")
                }
                ["pulls", "7", "artifacts", number] => artifact(hit, pr, number),
                _ => reply(StatusCode::NOT_FOUND, &[], "{}"),
            }
        }
        _ => reply(StatusCode::NOT_FOUND, &[], "{}"),
    }
}

const WRITTEN_AT: &str = "2026-02-01T00:00:00Z";

fn json_reply(status: StatusCode, value: &Value) -> Response {
    reply(
        status,
        &[("content-type", "application/json")],
        value.to_string(),
    )
}

/// The writes GitHub accepts on pull request #7: edit, comment and artifact publish.
fn write(hit: &Hit, pr: &mut Pr, rest: &[&str]) -> Response {
    let input = hit.json();
    match (&hit.method, rest) {
        (&Method::PATCH, ["pulls", "7"]) => {
            for field in ["title", "body"] {
                if let Some(value) = input.get(field) {
                    pr.pull[field] = value.clone();
                }
            }
            pr.pull["updated_at"] = json!(WRITTEN_AT);
            json_reply(StatusCode::OK, &pr.pull)
        }
        (&Method::POST, ["issues", "7", "comments"]) => {
            let id = 5000 + pr.lists.get("issue-comments").map_or(0, Vec::len) as u64;
            let mut created = comment(id, input["body"].as_str().unwrap_or_default());
            created["created_at"] = json!(WRITTEN_AT);
            pr.push("issue-comments", created.clone());
            json_reply(StatusCode::CREATED, &created)
        }
        (&Method::PUT, ["pulls", "7", "artifacts", name]) => {
            let name = percent_encoding::percent_decode_str(name)
                .decode_utf8()
                .unwrap()
                .into_owned();
            publish(pr, &name, &input)
        }
        _ => reply(StatusCode::NOT_FOUND, &[], "{}"),
    }
}

/// Creates or versions the artifact `name`, like GitHub's `PUT .../artifacts/{name}`.
fn publish(pr: &mut Pr, name: &str, input: &Value) -> Response {
    // No `artifacts` list is GitHub's 404 for a repository outside the preview.
    let Some(artifacts) = pr.lists.get_mut("artifacts") else {
        return reply(StatusCode::NOT_FOUND, &[], "{}");
    };
    let kind = input["type"].clone();
    if let Some(existing) = artifacts.iter_mut().find(|a| a["name"] == name) {
        if existing["type"] != kind {
            return json_reply(
                StatusCode::CONFLICT,
                &json!({"message": "Artifact type cannot be changed"}),
            );
        }
        existing["body"] = input["body"].clone();
        existing["commit_oid"] = input.get("commit_oid").cloned().unwrap_or(Value::Null);
        existing["updated_at"] = json!(WRITTEN_AT);
        return json_reply(StatusCode::OK, existing);
    }
    let number = artifacts
        .iter()
        .filter_map(|a| a["number"].as_u64())
        .max()
        .unwrap_or(0)
        + 1;
    let created = json!({
        "id": 1000 + number, "number": number, "type": kind, "name": name,
        "body": input["body"], "commit_oid": input.get("commit_oid").cloned().unwrap_or(Value::Null),
        "creator": {"login": "harnx-bot", "id": 2},
        "updated_by_actor": {"login": "harnx-bot", "id": 2},
        "created_at": WRITTEN_AT, "updated_at": WRITTEN_AT,
    });
    artifacts.push(created.clone());
    json_reply(StatusCode::CREATED, &created)
}

/// One artifact by number, in GitHub's envelope with its versions.
fn artifact(hit: &Hit, pr: &Pr, number: &str) -> Response {
    let found = pr.lists.get("artifacts").and_then(|artifacts| {
        artifacts.iter().find(|artifact| {
            artifact["number"]
                .as_u64()
                .map(|n| n.to_string())
                .as_deref()
                == Some(number)
        })
    });
    match found {
        Some(artifact) => conditional(
            hit,
            &json!({"artifact": artifact, "versions": [artifact], "has_next_page": false}),
            &[],
        ),
        None => reply(StatusCode::NOT_FOUND, &[], "{}"),
    }
}

fn wants_diff(hit: &Hit) -> bool {
    accepts(hit, "application/vnd.github.diff")
}

fn accepts(hit: &Hit, media_type: &str) -> bool {
    hit.headers
        .get("accept")
        .is_some_and(|accept| accept.as_bytes() == media_type.as_bytes())
}

/// The combined state GitHub derives from the latest statuses.
fn combined_state(statuses: &[Value]) -> &'static str {
    let states: Vec<&str> = statuses
        .iter()
        .filter_map(|s| s["state"].as_str())
        .collect();
    if states.iter().any(|s| *s == "failure" || *s == "error") {
        "failure"
    } else if states.is_empty() || states.contains(&"pending") {
        "pending"
    } else {
        "success"
    }
}

fn page(hit: &Hit, pr: &Pr, kind: &'static str) -> Response {
    let per_page = param(hit, "per_page").unwrap_or(30);
    let page = param(hit, "page").unwrap_or(1).max(1);
    let list = if kind == "status" { "statuses" } else { kind };
    let items: Vec<Value> = pr
        .lists
        .get(list)
        .map(|list| {
            list.iter()
                .skip((page - 1) * per_page)
                .take(per_page)
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let all = pr.lists.get(list).map(Vec::as_slice).unwrap_or_default();
    let value = match kind {
        "check-runs" => json!({"total_count": all.len(), "check_runs": items}),
        "status" => json!({
            "state": combined_state(all),
            "sha": SHA,
            "total_count": all.len(),
            "statuses": items,
        }),
        _ => Value::Array(items),
    };
    // GitHub would point at its own host; the watcher must never follow `Link`.
    conditional(
        hit,
        &value,
        &[(
            "link",
            "<https://foreign.example/next?page=2>; rel=\"next\"",
        )],
    )
}
