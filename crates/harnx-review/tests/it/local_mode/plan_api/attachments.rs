// SPDX-License-Identifier: MIT OR Apache-2.0

//! Plan attachments: their own origin, isolating headers, identical refusals and the local
//! `Host` check.

use super::*;

#[tokio::test]
async fn attachments_are_served_from_their_own_origin_with_isolating_headers() {
    let fx = Fixture::linked().await;
    let s = &fx.s;
    let view = fx.view().await;
    assert_eq!(view["attachments_enabled"], true);
    let href = attachment(&view, &s.html)["href"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(href.starts_with(&format!("http://{}/plans/", fx.attachment_host())));
    assert_ne!(fx.attachment_host(), fx.local.runtime.addr.to_string());
    // The link carries a credential derived from the token, never the token itself.
    let token = fx.local.plan_token.lock().unwrap().clone().unwrap();
    assert!(!href.contains(&token), "{href}");

    // HTML opens as original bytes, sandboxed so its scripts run on an opaque origin.
    let response = fx.fetch(&href_path(&view, &s.html)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let headers = response.headers().clone();
    assert_eq!(headers[header::X_FRAME_OPTIONS], "DENY");
    assert_eq!(headers[header::CACHE_CONTROL], "private, no-store");
    assert_eq!(headers[header::REFERRER_POLICY], "no-referrer");
    assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    assert_eq!(headers[header::CONTENT_TYPE], "text/html");
    assert_eq!(headers[header::CONTENT_DISPOSITION], "inline");
    assert_eq!(
        headers[header::CONTENT_SECURITY_POLICY],
        "sandbox allow-scripts allow-popups allow-forms; frame-ancestors 'none'"
    );
    assert!(!headers.contains_key(header::SET_COOKIE));
    assert!(!headers.contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN));
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    assert_eq!(&bytes[..], HTML);

    // Raster images keep the image sandbox.
    let response = fx.fetch(&href_path(&view, &s.png)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let headers = response.headers().clone();
    assert_eq!(headers[header::X_FRAME_OPTIONS], "DENY");
    assert_eq!(headers[header::CONTENT_TYPE], "image/png");
    let csp = headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
    assert!(csp.contains("sandbox"), "{csp}");
    assert!(!csp.contains("allow-scripts"), "{csp}");
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    assert_eq!(&bytes[..], PNG);
    let response = fx.fetch_as(Method::HEAD, &href_path(&view, &s.png)).await;
    assert_eq!(response.status(), StatusCode::OK);

    // A relative link inside the HTML resolves to a sibling under the same credential.
    let png_hash = s.png.to_string().rsplit('/').next().unwrap().to_owned();
    let sibling = url::Url::parse(&href).unwrap().join(&png_hash).unwrap();
    let response = fx.fetch(sibling.path()).await;
    assert_eq!(response.status(), StatusCode::OK, "{sibling}");

    // Over the bound and no preview type, after the 404 checks.
    let credential = credential_of(&href);
    for (media, expected, code) in [
        (&s.big, StatusCode::PAYLOAD_TOO_LARGE, "resource_limit"),
        (
            &s.svg,
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "attachment_no_preview",
        ),
    ] {
        let path = attachment_path(&s.plan, &credential, &media.to_string());
        let response = fx.fetch(&path).await;
        assert_eq!(response.status(), expected, "{media}");
        assert_eq!(response.headers()[header::X_FRAME_OPTIONS], "DENY");
        assert_eq!(body(response).await["error"], code, "{media}");
    }
}

#[tokio::test]
async fn attachment_refusals_all_look_the_same() {
    let fx = Fixture::linked().await;
    let s = &fx.s;
    let view = fx.view().await;
    let href = attachment(&view, &s.html)["href"]
        .as_str()
        .unwrap()
        .to_owned();
    let credential = credential_of(&href);
    let token = fx.local.plan_token.lock().unwrap().clone().unwrap();
    let html = s.html.to_string();
    let response = fx
        .fetch(&attachment_path(&s.plan, &credential, &html))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let response = fx
        .fetch(&attachment_path(
            &s.plan,
            &credential,
            "cid:media:ghost/abc/def",
        ))
        .await;
    let expected = (response.status(), body(response).await);
    assert_eq!(expected.0, StatusCode::NOT_FOUND);
    assert_eq!(expected.1["error"], "not_found");

    // Lowercase percent-encoding names the same object, but links use the canonical spelling.
    let alternate = html.replace("%2F", "%2f");
    assert_ne!(alternate, html);
    let unlinked_plan = plan_url("not-linked");
    for path in [
        attachment_path(&s.plan, "wrong", &html),
        attachment_path(&s.plan, &token, &html),
        attachment_path(&s.plan, &credential, &s.unlinked.to_string()),
        attachment_path(&s.plan, &credential, &s.missing.to_string()),
        attachment_path(&s.plan, &credential, &alternate),
        attachment_path(&unlinked_plan, &credential, &html),
        format!("/plans/{}/{credential}/media/x", encoded(&s.plan)),
        "/".into(),
        "/api/auth/session".into(),
        api(&s.plan, ""),
    ] {
        let response = fx.fetch(&path).await;
        assert_eq!(
            (response.status(), body(response).await),
            expected,
            "{path}"
        );
    }

    // A new generation gets a new token, so the old credential stops working.
    let keys: Vec<String> = {
        use futures_util::TryStreamExt;
        let kv = fx
            ._f
            .js
            .get_key_value("harnx_review_documents")
            .await
            .unwrap();
        let keys: Vec<String> = kv.keys().await.unwrap().try_collect().await.unwrap();
        for key in keys.iter().filter(|key| key.starts_with("p.")) {
            kv.purge(key).await.unwrap();
        }
        keys
    };
    assert!(keys.iter().any(|key| key.starts_with("p.")), "{keys:?}");
    link(&fx.local, &s.plan).await;
    let rotated = fx.view().await;
    assert_ne!(
        credential_of(attachment(&rotated, &s.html)["href"].as_str().unwrap()),
        credential
    );
    let response = fx
        .fetch(&attachment_path(&s.plan, &credential, &html))
        .await;
    assert_eq!((response.status(), body(response).await), expected);
    let response = fx.fetch(&href_path(&rotated, &s.html)).await;
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn attachment_listener_checks_host_and_method() {
    let fx = Fixture::linked().await;
    let view = fx.view().await;
    let path = href_path(&view, &fx.s.html);
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(header::HOST, "evil.test".parse().unwrap());
    let response = call(&fx.local.attachments, Method::GET, &path, &headers, None).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    let response = fx.fetch_as(Method::POST, &path).await;
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(response.headers()[header::ALLOW], "GET, HEAD");
    assert_eq!(response.headers()[header::X_FRAME_OPTIONS], "DENY");
    assert!(!response.headers().contains_key(header::SET_COOKIE));

    // The review listener no longer serves attachments.
    let old = format!(
        "{}?url={}",
        api(&fx.s.plan, "/attachment"),
        fx.s.html
            .to_string()
            .replace('%', "%25")
            .replace(':', "%3A")
    );
    let response = fx.read(&old).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND, "{old}");
}

#[tokio::test]
async fn unreadable_attachment_store_lists_attachments_as_unavailable() {
    let fx = Fixture::linked().await;
    let s = &fx.s;
    let path = href_path(&fx.view().await, &s.html);
    fx._f
        .js
        .delete_object_store(harnx_blob_store::ATTACHMENTS_BUCKET)
        .await
        .unwrap();

    // The plan still loads; its attachments can't be described and the listener says retry.
    let view = fx.view().await;
    let html = attachment(&view, &s.html);
    assert_eq!(
        (&html["eligible"], &html["reason"]),
        (&json!(false), &json!("unavailable"))
    );
    let response = fx.fetch(&path).await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(response.headers()[header::X_FRAME_OPTIONS], "DENY");
    assert_eq!(body(response).await["error"], "attachment_unavailable");
}

/// `create_attachment` stores files through `FileAttachmentStore`, so what it stores must open
/// in this preview like any other HTML attachment. The media type has no charset, and the
/// response is the file's own bytes.
#[tokio::test]
async fn html_stored_from_a_file_opens_in_the_preview() {
    use harnx_blob_store::file_attachment::FileUpload;
    let fx = Fixture::start().await;
    let page = "<!doctype html><meta charset=utf-8><p>Crème brûlée</p>\n".as_bytes();
    let stored = harnx_blob_store::FileAttachmentStore::new(fx._f.js.clone(), 1)
        .store(
            &session(),
            FileUpload {
                path: "page.html".into(),
                mime_type: None,
                bytes: page.to_vec(),
            },
        )
        .await
        .unwrap();
    let note = plan_cid(&session(), "review-me", PlanItem::Note("page".into()));
    let content = plans::serialize_note(&plans::NoteDocument {
        front: plans::NoteFrontMatter {
            id: "page".into(),
            summary: None,
            author: None,
            created_at: "2026-01-03T00:00:00Z".into(),
            updated_at: None,
        },
        body: format!("See [the page]({}).\n", stored.url),
    })
    .unwrap();
    plans::create_document(&fx.s.kv, &note, &content)
        .await
        .unwrap();
    link(&fx.local, &fx.s.plan).await;

    let view = fx.view().await;
    let listed = attachment(&view, &stored.url);
    assert_eq!(listed["eligible"], true, "{listed}");
    let response = fx.fetch(&href_path(&view, &stored.url)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let headers = response.headers().clone();
    assert_eq!(headers[header::CONTENT_TYPE], "text/html");
    assert_eq!(headers[header::CONTENT_DISPOSITION], "inline");
    assert_eq!(
        headers[header::CONTENT_SECURITY_POLICY],
        "sandbox allow-scripts allow-popups allow-forms; frame-ancestors 'none'"
    );
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    assert_eq!(&bytes[..], page);
}
