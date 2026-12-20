// SPDX-License-Identifier: MIT OR Apache-2.0

//! Plan reviews in OAuth mode: a signed-in session plus the token, attachments on a prefixed
//! base, and token backfill for older documents.

use super::*;

/// A seeded plan with a linked review: the store, its token and its generation.
async fn opened(f: &AuthFixture) -> (Seeded, Arc<ReviewStore>, String, String) {
    let s = seed(&f.js).await;
    let store = ReviewStore::open(&f.js, 1, ReviewPolicy::default())
        .await
        .unwrap();
    let opened = store
        .open_plan_review(&s.target, "http://127.0.0.1:1/plans/x")
        .await
        .unwrap();
    let token = opened.review.access_token.unwrap().expose().to_owned();
    (s, store, token, opened.review.generation)
}

/// `path` under the hosted router's `/review` public base.
fn prefixed(path: &str) -> String {
    format!("/review{path}")
}

#[tokio::test]
async fn hosted_plan_reviews_need_a_session_and_the_token() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let (s, store, token, generation) = opened(&f).await;
    let app = super::super::hosted_router(&f, store).await;
    let get = |path: String, headers: axum::http::HeaderMap| {
        let app = app.clone();
        async move {
            let response = call(&app, Method::GET, &prefixed(&path), &headers, None).await;
            let status = response.status();
            let csp = response
                .headers()
                .get(header::CONTENT_SECURITY_POLICY)
                .map(|v| v.to_str().unwrap().to_owned());
            (status, csp, response)
        }
    };

    // Signed out: the shell still loads (so the deep link survives login), the API doesn't.
    let (status, csp, _) = get(page(&s.plan), Default::default()).await;
    assert_eq!(status, StatusCode::OK);
    // Without --attachment-base the shell's image policy is unchanged.
    assert_eq!(csp.as_deref(), Some("img-src 'self' data: blob:"));
    let (status, _, _) = get(api(&s.plan, ""), Default::default()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let cookie = f.login(&app, 7).await;
    let (status, _, response) = get(api(&s.plan, ""), headers(&cookie)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let missing = body(response).await;
    assert_eq!(missing["error"], "not_found");
    let mut with_token = headers(&cookie);
    with_token.insert("x-review-token", "wrong".parse().unwrap());
    let (status, _, response) = get(api(&s.plan, ""), with_token.clone()).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body(response).await, missing);

    with_token.insert("x-review-token", token.parse().unwrap());
    let (status, _, response) = get(api(&s.plan, ""), with_token).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(response.headers()[header::X_FRAME_OPTIONS], "DENY");
    let view = body(response).await;
    assert_eq!(view["attachments_enabled"], false);
    assert!(view["attachments"]
        .as_array()
        .unwrap()
        .iter()
        .all(|attachment| attachment["href"].is_null()));
    assert!(!view.to_string().contains(&token));

    // Comments are written as the signed-in GitHub user.
    let csrf = AuthFixture::csrf(&app, &cookie).await;
    let mut write = crate::nats_auth::fixture::mutation_headers(&cookie, &csrf);
    write.insert("x-review-token", token.parse().unwrap());
    let revision = item(&view, &s.task)["revision"].as_u64().unwrap();
    let request = comment(&json!(generation), &s.task, Some(revision), lines(1, 1));
    let path = prefixed(&api(&s.plan, "/comments"));
    let response = call(&app, Method::POST, &path, &write, Some(request)).await;
    let status = response.status();
    let review = body(response).await;
    assert_eq!(status, StatusCode::OK, "{review}");
    let author = &comments(&review)[0]["author"];
    assert_eq!(author["kind"], "github", "{author}");
    assert!(author["login"].is_string(), "{author}");
    assert!(!review.to_string().contains(&token));
}

#[tokio::test]
async fn hosted_attachments_are_served_under_a_prefixed_base_on_another_host() {
    use harnx_review::reviews::api::plan::{
        attachment::{self, AttachmentState},
        AttachmentOrigin, PlanAccess,
    };
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let (s, store, token, _) = opened(&f).await;
    let access = Arc::new(PlanAccess::new(AttachmentOrigin {
        base: Some("http://127.0.0.2:9/files/".parse().unwrap()),
    }));
    let app = super::super::hosted_router_with(&f, store.clone(), access).await;
    let response = call(
        &app,
        Method::GET,
        &prefixed(&page(&s.plan)),
        &Default::default(),
        None,
    )
    .await;
    assert_eq!(
        response.headers()[header::CONTENT_SECURITY_POLICY],
        "img-src 'self' data: blob: http://127.0.0.2:9"
    );

    let cookie = f.login(&app, 7).await;
    let mut read = headers(&cookie);
    read.insert("x-review-token", token.parse().unwrap());
    let path = prefixed(&api(&s.plan, ""));
    let response = call(&app, Method::GET, &path, &read, None).await;
    assert_eq!(response.status(), StatusCode::OK);
    let view = body(response).await;
    assert_eq!(view["attachments_enabled"], true);
    let href = attachment(&view, &s.html)["href"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        href.starts_with("http://127.0.0.2:9/files/plans/"),
        "{href}"
    );
    // The agent segment keeps its escape through the URL.
    assert!(href.contains("/media/pantheon%2Fdaedalus/"), "{href}");

    let js = async_nats::jetstream::new(async_nats::connect(f.nats_url()).await.unwrap());
    let files = attachment::router(
        AttachmentState {
            store,
            plans: Arc::new(harnx_review::plan_source::NatsPlanSource::new(js)),
            base_path: "/files/".into(),
        },
        &harnx_review::listener::Bounds::default(),
        None,
    );
    let fetch = |path: String| {
        let files = files.clone();
        async move { call(&files, Method::GET, &path, &Default::default(), None).await }
    };
    let response = fetch(href_path(&view, &s.html)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(!response.headers().contains_key(header::SET_COOKIE));
    // Outcome order holds under the prefix: unknown credential 404 before 413 or 415.
    let credential = credential_of(&href.replace("/files", ""));
    for (media, status) in [
        (&s.big, StatusCode::PAYLOAD_TOO_LARGE),
        (&s.svg, StatusCode::UNSUPPORTED_MEDIA_TYPE),
    ] {
        let path = format!(
            "/files{}",
            attachment_path(&s.plan, &credential, &media.to_string())
        );
        assert_eq!(fetch(path).await.status(), status, "{media}");
        let path = format!(
            "/files{}",
            attachment_path(&s.plan, "wrong", &media.to_string())
        );
        assert_eq!(fetch(path).await.status(), StatusCode::NOT_FOUND, "{media}");
    }
    // Without the prefix nothing is served.
    let unprefixed = attachment_path(&s.plan, &credential, &s.html.to_string());
    assert_eq!(fetch(unprefixed).await.status(), StatusCode::NOT_FOUND);
}

/// A plan review stored before tokens existed gets exactly one on its next link, even when two
/// replicas link it at once.
#[tokio::test]
async fn links_backfill_one_token_into_older_plan_reviews() {
    use futures_util::TryStreamExt;
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let s = seed(&f.js).await;
    let open = || async {
        ReviewStore::open(&f.js, 1, ReviewPolicy::default())
            .await
            .unwrap()
    };
    let (a, b) = (open().await, open().await);
    let first = a
        .open_plan_review(&s.target, "http://x/plans/p")
        .await
        .unwrap();
    let generation = first.review.generation.clone();

    // Strip the token the way a document written by an older release looks.
    let kv = f.js.get_key_value("harnx_review_documents").await.unwrap();
    let keys: Vec<String> = kv.keys().await.unwrap().try_collect().await.unwrap();
    let key = keys.iter().find(|key| key.starts_with("p.")).unwrap();
    let mut stored: Value = serde_json::from_slice(&kv.get(key).await.unwrap().unwrap()).unwrap();
    assert!(stored["access_token"].is_string());
    stored.as_object_mut().unwrap().remove("access_token");
    kv.put(key, serde_json::to_vec(&stored).unwrap().into())
        .await
        .unwrap();
    assert!(a
        .read(&s.target)
        .await
        .unwrap()
        .unwrap()
        .review
        .access_token
        .is_none());

    let (left, right) = tokio::join!(
        a.open_plan_review(&s.target, "http://x/plans/p"),
        b.open_plan_review(&s.target, "http://x/plans/p"),
    );
    let (left, right) = (left.unwrap(), right.unwrap());
    let token = left.review.access_token.clone().unwrap();
    assert_eq!(right.review.access_token.as_ref(), Some(&token));
    assert_ne!(Some(&token), first.review.access_token.as_ref());
    let reread = a.read(&s.target).await.unwrap().unwrap();
    assert_eq!(reread.review.access_token, Some(token));
    // Backfilling is not a new generation: comments and links stay valid.
    assert_eq!(reread.review.generation, generation);
}
