// SPDX-License-Identifier: MIT OR Apache-2.0

//! Every plan route refuses a missing or wrong token, and every write refuses another
//! generation, with the same 404 an unlinked plan gets.

use super::*;

/// One plan API request: method, path suffix and JSON body.
type Route = (Method, String, Option<Value>);

/// Every plan route after the read, with bodies valid for `generation` and comment `id`.
fn routes(generation: &Value, id: &str, revision: u64, s: &Seeded) -> Vec<Route> {
    let comment_path = format!("/comments/{id}");
    vec![
        (Method::GET, "/feedback".into(), None),
        (
            Method::POST,
            "/comments".into(),
            Some(comment(generation, &s.task, Some(revision), lines(1, 1))),
        ),
        (
            Method::PATCH,
            comment_path.clone(),
            Some(json!({"generation": generation, "content_version": 1, "body": "x"})),
        ),
        (
            Method::POST,
            format!("{comment_path}/replies"),
            Some(json!({"generation": generation, "version": 1, "body": "x"})),
        ),
        (
            Method::PUT,
            format!("{comment_path}/completed"),
            Some(json!({"generation": generation, "version": 1, "completed": true})),
        ),
        (
            Method::DELETE,
            comment_path,
            Some(json!({"generation": generation, "content_version": 1})),
        ),
        (
            Method::POST,
            "/submit".into(),
            Some(json!({"generation": generation, "expected_revision": 0, "selected": []})),
        ),
    ]
}

async fn send(fx: &Fixture, (method, suffix, body): &Route) -> (StatusCode, Value) {
    let path = api(&fx.s.plan, suffix);
    match body {
        None => fx.local.get(&path).await,
        Some(body) => {
            let headers = fx.local.write_headers();
            fx.local
                .send(method.clone(), &path, &headers, body.clone())
                .await
        }
    }
}

#[tokio::test]
async fn every_plan_route_needs_the_token_and_writes_need_the_generation() {
    let fx = Fixture::linked().await;
    let s = &fx.s;
    let token = fx.local.plan_token.lock().unwrap().clone().unwrap();
    let (_, unlinked) = fx.local.get(&api(&plan_url("not-linked"), "")).await;
    assert_eq!(unlinked["error"], "not_found");
    let (generation, revision, id) = fx.task_comment().await;

    for route in routes(&generation, &id, revision, s) {
        for presented in [None, Some("wrong".to_owned()), Some(format!("{token}x"))] {
            *fx.local.plan_token.lock().unwrap() = presented.clone();
            let (status, error) = send(&fx, &route).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{route:?} {presented:?}");
            assert_eq!(error, unlinked, "{route:?} {presented:?}");
        }
    }
    *fx.local.plan_token.lock().unwrap() = Some(token);

    // With the token, a write for another generation gets the same answer.
    for route in routes(&json!("stale"), &id, revision, s)
        .into_iter()
        .filter(|(_, _, body)| body.is_some())
    {
        let (status, error) = send(&fx, &route).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{route:?}");
        assert_eq!(error, unlinked, "{route:?}");
    }

    // Nothing above changed the review: the one comment is untouched.
    let view = fx.view().await;
    let stored = comments(&view["review"]);
    assert_eq!(stored.len(), 1, "{view}");
    assert_eq!(stored[0]["content_version"], 1, "{view}");
    assert_eq!(stored[0]["completed"], false, "{view}");
}

#[tokio::test]
async fn an_attachment_of_a_deleted_plan_is_the_uniform_not_found() {
    let fx = Fixture::linked().await;
    let s = &fx.s;
    let href = href_path(&fx.view().await, &s.html);
    assert_eq!(fx.fetch(&href).await.status(), StatusCode::OK);
    let (_, unlinked) = fx.local.get(&api(&plan_url("not-linked"), "")).await;

    // The review and its credential stay valid; the plan they name is gone.
    {
        use futures_util::TryStreamExt;
        let keys: Vec<String> = s.kv.keys().await.unwrap().try_collect().await.unwrap();
        assert!(!keys.is_empty());
        for key in keys {
            s.kv.purge(&key).await.unwrap();
        }
    }
    let response = fx.fetch(&href).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(body(response).await, unlinked);
}
