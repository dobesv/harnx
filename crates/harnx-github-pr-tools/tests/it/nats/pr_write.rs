// SPDX-License-Identifier: MIT OR Apache-2.0

//! The write tools against the mock: only the given fields are sent, input is checked
//! before any request, GitHub's statuses map to named errors, and an artifact published
//! over NATS reads back byte for byte.

use super::{message, pr_read::encoded_len, pr_read_delivery::request, Env, Session, PR_URL};
use crate::{
    fetch::world_with,
    mock::{reply, Hit, Mock, Pr},
};
use axum::{
    body::{Body, Bytes},
    http::{Method, StatusCode},
    response::Response,
};
use harnx_core::instance::ServerScope;
use harnx_github_pr_tools::tools::{download::GithubWeb, GithubPrTools};
use harnx_nats_common::connect::NatsConnection;
use harnx_toolset_server::{serve_with_shutdown, ServeLifecycle};
use serde_json::{json, Value};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
use url::Url;

const UPDATE: &str = "update_pull_request";
const COMMENT: &str = "comment_on_pull_request";
const PUBLISH: &str = "publish_pull_request_artifact";
const LIST: &str = "list_pull_request_artifacts";
const GET: &str = "get_pull_request_artifact";
const VERSION: &str = "2026-03-10";
const SHA: &str = "6dcb09b5b57875f334f61aebed695e2e4193db5e";
const CAP: usize = 262_144;

async fn call(
    tools: &GithubPrTools,
    session: &Session,
    tool: &str,
    mut args: Value,
) -> Result<Value, harnx_toolset::ToolInvokeError> {
    args["pr_url"] = json!(PR_URL);
    super::call(tools, session, tool, args).await
}

/// Pull request #7 in a repository inside the artifacts preview (no artifacts yet).
fn previewed() -> Pr {
    let mut pr = Pr::open("o", "r");
    pr.lists.insert("artifacts", Vec::new());
    pr
}

async fn env_with(pr: Pr) -> Env {
    Env::with_mock(Mock::start(world_with(pr)).await).await
}

fn writes(env: &Env) -> Vec<Hit> {
    env.mock
        .hits()
        .into_iter()
        .filter(|hit| hit.method != Method::GET)
        .collect()
}

fn with_origin(env: &Env) -> GithubPrTools {
    let web = GithubWeb::new(Some(Url::parse("https://github.com").unwrap()), 1).unwrap();
    env.tools_with_web(env.tools_access(), None, web)
}

fn encoded(text: &str) -> usize {
    serde_json::to_string(text).unwrap().len()
}

/// A body of multibyte and escape-heavy text whose JSON encoding is just under the cap.
fn near_limit_body(tag: &str) -> String {
    let unit = "é漢\"\\\n🎉\t<a href=\"x\">";
    let step = encoded(unit) - 2;
    let mut body = format!("{tag}\n");
    let mut size = encoded(&body);
    while size + step <= CAP {
        body.push_str(unit);
        size += step;
    }
    body.push_str(&".".repeat(CAP - size));
    assert_eq!(encoded(&body), CAP);
    assert!(body.len() < CAP);
    body
}

#[tokio::test]
async fn update_sends_only_the_given_fields_and_returns_a_summary() {
    let env = env_with(Pr::open("o", "r")).await;
    let session = env.session().await;
    let result = call(
        &env.tools,
        &session,
        UPDATE,
        json!({"title": "Better title"}),
    )
    .await
    .unwrap();
    assert_eq!(
        result,
        json!({
            "pull_request": "o/r#7",
            "number": 7,
            "title": "Better title",
            "html_url": PR_URL,
            "updated_at": "2026-02-01T00:00:00Z",
        })
    );
    let hits = writes(&env);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].method, Method::PATCH);
    assert_eq!(hits[0].route(), "repos/o/r/pulls/7");
    assert_eq!(hits[0].json(), json!({"title": "Better title"}));

    env.mock.clear();
    let body = "é".repeat(65_536);
    let result = call(&env.tools, &session, UPDATE, json!({"body": body}))
        .await
        .unwrap();
    let hits = writes(&env);
    assert_eq!(hits[0].json(), json!({"body": body}));
    assert!(
        result.get("body").is_none(),
        "no echo of the body: {result}"
    );
    assert!(encoded_len(&result) < 1024, "a small summary");

    env.mock.clear();
    call(
        &env.tools,
        &session,
        UPDATE,
        json!({"title": "T", "body": ""}),
    )
    .await
    .unwrap();
    assert_eq!(writes(&env)[0].json(), json!({"title": "T", "body": ""}));
}

#[tokio::test]
async fn invalid_updates_and_comments_send_nothing() {
    let env = env_with(Pr::open("o", "r")).await;
    let session = env.session().await;
    let too_long = "x".repeat(65_537);
    for (tool, args) in [
        (UPDATE, json!({})),
        (UPDATE, json!({"title": "  "})),
        (UPDATE, json!({"body": too_long})),
        (COMMENT, json!({"body": " \n"})),
        (COMMENT, json!({"body": too_long})),
    ] {
        let error = message(call(&env.tools, &session, tool, args.clone()).await);
        assert!(error.starts_with("invalid_request:"), "{tool} {error}");
    }
    assert!(env.mock.hits().is_empty(), "{:?}", env.mock.hits());
}

#[tokio::test]
async fn comment_posts_to_the_issue_comments_and_returns_its_id() {
    let env = env_with(Pr::open("o", "r")).await;
    let session = env.session().await;
    let result = call(
        &env.tools,
        &session,
        COMMENT,
        json!({"body": "Looks good."}),
    )
    .await
    .unwrap();
    assert_eq!(result["id"], 5000);
    assert_eq!(
        result["html_url"],
        "https://github.com/o/r/pull/7#issuecomment-5000"
    );
    assert_eq!(result["pull_request"], "o/r#7");
    let hits = writes(&env);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].method, Method::POST);
    assert_eq!(hits[0].route(), "repos/o/r/issues/7/comments");
    assert_eq!(hits[0].json(), json!({"body": "Looks good."}));
}

#[tokio::test]
async fn publish_puts_by_encoded_name_with_the_preview_version() {
    let env = env_with(previewed()).await;
    let session = env.session().await;
    let tools = with_origin(&env);
    let name = "Review notes é.v2";
    let result = call(
        &tools,
        &session,
        PUBLISH,
        json!({"name": name, "body": "# Hi"}),
    )
    .await
    .unwrap();
    assert_eq!(result["created"], true);
    assert_eq!(result["number"], 1);
    assert_eq!(result["name"], name);
    assert_eq!(result["type"], "generic");
    assert_eq!(
        result["html_url"],
        "https://github.com/o/r/pull/7/artifacts/1"
    );
    let hits = writes(&env);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].method, Method::PUT);
    assert_eq!(
        hits[0].route(),
        "repos/o/r/pulls/7/artifacts/Review%20notes%20%C3%A9.v2"
    );
    assert_eq!(
        hits[0].headers.get("x-github-api-version").unwrap(),
        VERSION
    );
    assert_eq!(hits[0].json(), json!({"type": "generic", "body": "# Hi"}));

    env.mock.clear();
    let args = json!({"name": name, "body": "# Hi again", "commit_oid": SHA});
    let result = call(&tools, &session, PUBLISH, args).await.unwrap();
    assert_eq!(result["created"], false);
    assert_eq!(result["number"], 1);
    assert_eq!(result["commit_oid"], SHA);
    assert_eq!(
        writes(&env)[0].json(),
        json!({"type": "generic", "body": "# Hi again", "commit_oid": SHA})
    );

    // Without a known web origin the URL is left out rather than guessed.
    let args = json!({"name": "page", "body": "<p>x</p>", "type": "embedded_html"});
    let result = call(&env.tools, &session, PUBLISH, args).await.unwrap();
    assert_eq!(result["type"], "embedded_html");
    assert_eq!(result["number"], 2);
    assert!(result.get("html_url").is_none(), "{result}");
}

#[tokio::test]
async fn invalid_artifacts_send_nothing() {
    let env = env_with(previewed()).await;
    let session = env.session().await;
    let escape_heavy = "\"".repeat(200_000);
    assert!(escape_heavy.len() < CAP);
    let over = format!("{}x", near_limit_body("over"));
    let invalid = "invalid_artifact_input:";
    let too_large = "artifact_too_large:";
    let cases = [
        (json!({"name": "123", "body": "x"}), invalid),
        (json!({"name": "a/b", "body": "x"}), invalid),
        (json!({"name": "-a", "body": "x"}), invalid),
        (json!({"name": "a.", "body": "x"}), invalid),
        (json!({"name": "a".repeat(232), "body": "x"}), invalid),
        (json!({"name": "a", "body": "  "}), invalid),
        (json!({"name": "a", "body": "a\0b"}), invalid),
        (
            json!({"name": "a", "body": "x", "commit_oid": "ABC"}),
            invalid,
        ),
        (
            json!({"name": "a", "body": "x", "commit_oid": &SHA[..12]}),
            invalid,
        ),
        (json!({"name": "a", "body": escape_heavy}), too_large),
        (json!({"name": "a", "body": over}), too_large),
    ];
    for (args, code) in cases {
        let error = message(call(&env.tools, &session, PUBLISH, args).await);
        assert!(error.starts_with(code), "{error}");
    }
    assert!(env.mock.hits().is_empty(), "{:?}", env.mock.hits());
    // The longest valid name and a body exactly at the cap are accepted.
    let args = json!({"name": "a".repeat(231), "body": near_limit_body("max")});
    call(&env.tools, &session, PUBLISH, args).await.unwrap();
}

#[tokio::test]
async fn artifact_statuses_map_to_named_errors() {
    let env = Env::with_hook(world_with(previewed()), |hit: &Hit| {
        let name = hit.route().rsplit('/').next()?;
        let (status, headers): (StatusCode, &[(&str, &str)]) = match name {
            "missing" => (StatusCode::NOT_FOUND, &[]),
            "conflict" => (StatusCode::CONFLICT, &[]),
            "rejected" => (StatusCode::UNPROCESSABLE_ENTITY, &[]),
            "limited" => (StatusCode::TOO_MANY_REQUESTS, &[("retry-after", "30")]),
            _ => return None,
        };
        Some(reply(
            status,
            headers,
            json!({"message": format!("{name} says GitHub")}).to_string(),
        ))
    })
    .await;
    let session = env.session().await;
    for (name, code) in [
        ("missing", "artifacts_unavailable:"),
        ("conflict", "artifact_conflict:"),
        ("rejected", "invalid_artifact_input:"),
        ("limited", "rate_limited:"),
    ] {
        let args = json!({"name": name, "body": "x"});
        let error = message(call(&env.tools, &session, PUBLISH, args).await);
        assert!(error.starts_with(code), "{name}: {error}");
        if name == "limited" {
            assert!(error.contains("Retry-After: 30 seconds"), "{error}");
        } else {
            assert!(error.contains(&format!("{name} says GitHub")), "{error}");
        }
    }
    // A repository outside the preview answers 404 too.
    let env = env_with(Pr::open("o", "r")).await;
    let session = env.session().await;
    let error = message(
        call(
            &env.tools,
            &session,
            PUBLISH,
            json!({"name": "a", "body": "x"}),
        )
        .await,
    );
    assert!(error.starts_with("artifacts_unavailable:"), "{error}");
}

#[tokio::test]
async fn a_near_limit_artifact_round_trips_over_nats() {
    let env = env_with(previewed()).await;
    let scope = ServerScope::new();
    let shutdown = CancellationToken::new();
    let server = tokio::spawn(serve_with_shutdown(
        Arc::new(env.tools_with(env.tools_access(), None)),
        scope.clone(),
        NatsConnection {
            client: env.client.clone(),
            replicas: 1,
        },
        ServeLifecycle::new(shutdown.clone(), None),
    ));
    let first = near_limit_body("first");
    let second = near_limit_body("second");
    let mut numbers = Vec::new();
    for (call_id, body, created) in [("publish-1", &first, true), ("publish-2", &second, false)] {
        let args = json!({"pr_url": PR_URL, "name": "review", "body": body, "commit_oid": SHA});
        let result = request(&env, &scope, PUBLISH, call_id, args).await;
        assert_eq!(result["created"], created, "{result}");
        numbers.push(result["number"].clone());
    }
    assert_eq!(numbers[0], numbers[1]);
    let put = &writes(&env)[1];
    assert_eq!(put.json()["body"].as_str().unwrap(), second.as_str());

    let list = request(&env, &scope, LIST, "list", json!({"pr_url": PR_URL})).await;
    assert_eq!(list["total_artifacts"], 1, "{list}");
    assert_eq!(list["artifacts"][0]["name"], "review");
    assert_eq!(list["artifacts"][0]["body_bytes"], second.len());

    let mut rebuilt = String::new();
    let mut args =
        json!({"pr_url": PR_URL, "artifact_number": numbers[0], "max_output_bytes": 65536});
    for page in 0.. {
        let result = request(&env, &scope, GET, &format!("get-{page}"), args.clone()).await;
        rebuilt.push_str(result["body"].as_str().unwrap());
        let Some(next) = result["next_body_offset"].as_u64() else {
            break;
        };
        args["body_offset"] = next.into();
        args["expected_body_sha256"] = result["body_sha256"].clone();
    }
    assert_eq!(rebuilt.as_bytes(), second.as_bytes());
    shutdown.cancel();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn comments_go_only_to_pull_requests() {
    let env = env_with(Pr::open("o", "r")).await;
    let session = env.session().await;
    // #8 is an issue (or nothing): GitHub's pulls endpoint answers 404 for it.
    let args = json!({"repo": "o/r", "number": 8, "body": "hello"});
    let error = message(super::call(&env.tools, &session, COMMENT, args).await);
    assert!(error.starts_with("pr_not_accessible:"), "{error}");
    assert!(error.contains("nothing was posted"), "{error}");
    assert!(writes(&env).is_empty(), "{:?}", writes(&env));
}

/// How GitHub answers the write under test.
#[derive(Clone, Copy, Debug)]
enum Answer {
    Status(StatusCode),
    /// A 2xx whose body breaks off: the connection failed mid-reply.
    BrokenBody,
    /// A 201 that isn't JSON.
    Malformed,
}

fn answer(answer: Answer) -> Response {
    let json = [("content-type", "application/json")];
    match answer {
        Answer::Status(status) => reply(
            status,
            &json,
            json!({"message": format!("GitHub says {status}")}).to_string(),
        ),
        Answer::BrokenBody => {
            let chunks: Vec<Result<Bytes, std::io::Error>> = vec![
                Ok(Bytes::from_static(b"{\"id\": 1")),
                Err(std::io::Error::other("connection reset")),
            ];
            reply(
                StatusCode::CREATED,
                &json,
                Body::from_stream(futures_util::stream::iter(chunks)),
            )
        }
        Answer::Malformed => reply(StatusCode::CREATED, &json, "<html>not json</html>"),
    }
}

/// An env whose writes all get `answered`; reads go to the mock.
async fn answering(answered: Answer) -> Env {
    Env::with_hook(world_with(previewed()), move |hit: &Hit| {
        (hit.method != Method::GET).then(|| answer(answered))
    })
    .await
}

fn write_args(tool: &str) -> Value {
    match tool {
        UPDATE => json!({"title": "New title"}),
        COMMENT => json!({"body": "Looks good."}),
        _ => json!({"name": "review", "body": "# Review"}),
    }
}

/// A 5xx, a redirect, a reply cut off mid-body, or a 2xx that can't be read: GitHub may
/// have applied the write, so it's reported as unknown and never sent twice.
#[tokio::test]
async fn unclear_write_outcomes_are_unavailable_and_sent_once() {
    for answered in [
        Answer::Status(StatusCode::BAD_GATEWAY),
        Answer::Status(StatusCode::MOVED_PERMANENTLY),
        Answer::Status(StatusCode::TEMPORARY_REDIRECT),
        Answer::Status(StatusCode::INTERNAL_SERVER_ERROR),
        Answer::BrokenBody,
        Answer::Malformed,
    ] {
        let env = answering(answered).await;
        let session = env.session().await;
        for tool in [UPDATE, COMMENT, PUBLISH] {
            env.mock.clear();
            let error = message(call(&env.tools, &session, tool, write_args(tool)).await);
            assert!(
                error.starts_with("github_unavailable:"),
                "{answered:?} {tool}: {error}"
            );
            assert!(
                error.contains("may or may not"),
                "{answered:?} {tool}: {error}"
            );
            assert_eq!(writes(&env).len(), 1, "{answered:?} {tool}: sent once");
        }
    }
}

/// A redirected write names where GitHub pointed and that the repository may have moved.
#[tokio::test]
async fn a_redirected_write_names_its_target() {
    const MOVED: &str = "https://api.github.example/repositories/42/issues/7/comments";
    let env = Env::with_hook(world_with(previewed()), |hit: &Hit| {
        (hit.method != Method::GET).then(|| {
            reply(
                StatusCode::MOVED_PERMANENTLY,
                &[("content-type", "application/json"), ("location", MOVED)],
                r#"{"message": "Moved Permanently"}"#,
            )
        })
    })
    .await;
    let session = env.session().await;
    for tool in [UPDATE, COMMENT, PUBLISH] {
        env.mock.clear();
        let error = message(call(&env.tools, &session, tool, write_args(tool)).await);
        assert!(error.starts_with("github_unavailable:"), "{tool}: {error}");
        assert!(
            error.contains(&format!("redirecting to {MOVED}")),
            "{tool}: {error}"
        );
        assert!(error.contains("renamed or transferred"), "{tool}: {error}");
        assert!(error.contains("may or may not"), "{tool}: {error}");
        assert_eq!(writes(&env).len(), 1, "{tool}: sent once");
    }
}

/// Definite refusals of an update or comment name what happened and say nothing changed.
#[tokio::test]
async fn refused_updates_and_comments_map_to_named_errors() {
    for (status, code, detail) in [
        (StatusCode::NOT_FOUND, "pr_not_accessible:", "404"),
        (
            StatusCode::FORBIDDEN,
            "github_request_failed:",
            "permission",
        ),
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            "github_request_failed:",
            "Nothing was changed",
        ),
    ] {
        let env = answering(Answer::Status(status)).await;
        let session = env.session().await;
        for tool in [UPDATE, COMMENT] {
            env.mock.clear();
            let error = message(call(&env.tools, &session, tool, write_args(tool)).await);
            assert!(error.starts_with(code), "{status} {tool}: {error}");
            assert!(error.contains(detail), "{status} {tool}: {error}");
            assert_eq!(writes(&env).len(), 1, "{status} {tool}");
        }
    }
}
