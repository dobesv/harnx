// SPDX-License-Identifier: MIT OR Apache-2.0

//! The artifact tools against the mock: the preview version header, paging, 404s,
//! body pages and attachment downloads through a recording transport.

use super::{message, Env, Session, PR_URL};
use crate::{
    fetch::world_with,
    mock::{param, query_value, Hit, Mock, Pr},
};
use async_trait::async_trait;
use futures_util::{stream, StreamExt};
use harnx_blob_store::media::{ensure_attachments_bucket, get_media};
use harnx_core::cid_url::CidUrl;
use harnx_github_pr_tools::tools::{
    download::{DownloadTransport, GithubWeb, Hop, HopResponse, MAX_ATTACHMENT_BYTES},
    GithubPrTools,
};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use url::Url;

const LIST: &str = "list_pull_request_artifacts";
const GET: &str = "get_pull_request_artifact";
const ATTACHMENT: &str = "read_pull_request_artifact_attachment";
const VERSION: &str = "2026-03-10";
const ASSET: &str = "https://github.com/user-attachments/assets/0a1b2c3d-4e5f";
const CDN: &str = "https://objects.githubusercontent.com/github-production-user-asset/x?sig=1";

fn artifact(number: u64, body: &str) -> Value {
    json!({
        "id": 1000 + number, "number": number, "type": "generic",
        "name": format!("report-{number}"), "body": body,
        "commit_oid": "6dcb09b5b57875f334f61aebed695e2e4193db5e",
        "creator": {"login": "ci-bot", "id": 1},
        "updated_by_actor": {"login": "ci-bot", "id": 1},
        "created_at": "2026-01-01T00:00:00Z", "updated_at": "2026-01-02T00:00:00Z",
    })
}

fn pr_with(artifacts: impl IntoIterator<Item = Value>) -> Pr {
    let mut pr = Pr::open("o", "r");
    pr.lists
        .insert("artifacts", artifacts.into_iter().collect());
    pr
}

async fn env_with(pr: Pr) -> Env {
    Env::with_mock(Mock::start(world_with(pr)).await).await
}

async fn call(
    tools: &GithubPrTools,
    session: &Session,
    tool: &str,
    mut args: Value,
) -> Result<Value, harnx_toolset::ToolInvokeError> {
    args["pr_url"] = json!(PR_URL);
    super::call(tools, session, tool, args).await
}

fn artifact_hits(env: &Env) -> Vec<Hit> {
    env.mock
        .hits()
        .into_iter()
        .filter(|hit| hit.route().contains("/artifacts"))
        .collect()
}

fn versioned(hit: &Hit) -> bool {
    hit.headers
        .get("x-github-api-version")
        .is_some_and(|value| value == VERSION)
}

#[tokio::test]
async fn list_reads_every_page_with_the_preview_version_and_commit() {
    let body = format!("![shot]({ASSET})\nsee <img src=\"{ASSET}\"> and https://example.com/x");
    let env = env_with(pr_with((1..=130).map(|n| artifact(n, &body)))).await;
    let session = env.session().await;
    let result = call(&env.tools, &session, LIST, json!({"commit_oid": "all"}))
        .await
        .unwrap();
    assert_eq!(result["total_artifacts"], 130);
    assert_eq!(result["commit_oid"], "all");
    assert_eq!(result["complete"], true, "{result}");
    let first = &result["artifacts"][0];
    assert_eq!(first["number"], 1);
    assert_eq!(first["name"], "report-1");
    assert_eq!(first["creator"], "ci-bot");
    assert_eq!(first["body_bytes"], body.len());
    assert_eq!(first["attachment_urls"], json!([ASSET]));
    assert!(first.get("body").is_none());
    let hits = artifact_hits(&env);
    assert_eq!(hits.len(), 2, "two pages of 100");
    assert_eq!(param(&hits[1], "page"), Some(2));
    for hit in &hits {
        assert!(versioned(hit), "{hit:?}");
        assert_eq!(query_value(hit, "commit_oid").as_deref(), Some("all"));
    }
    env.mock.clear();
    call(&env.tools, &session, LIST, json!({})).await.unwrap();
    let hit = &artifact_hits(&env)[0];
    assert_eq!(query_value(hit, "commit_oid").as_deref(), Some("current"));
}

#[tokio::test]
async fn a_list_over_the_page_cap_is_incomplete() {
    let env = env_with(pr_with((1..=2001).map(|n| artifact(n, "x")))).await;
    let session = env.session().await;
    let result = call(&env.tools, &session, LIST, json!({})).await.unwrap();
    assert_eq!(result["complete"], false);
    assert_eq!(result["incomplete_reason"], "page_cap");
    assert_eq!(result["total_artifacts"], 2000);
    assert_eq!(artifact_hits(&env).len(), 20);
}

#[tokio::test]
async fn artifact_404s_are_named() {
    let env = env_with(Pr::open("o", "r")).await;
    let session = env.session().await;
    let error = message(call(&env.tools, &session, LIST, json!({})).await);
    assert!(error.starts_with("artifacts_unavailable:"), "{error}");
    let error = message(call(&env.tools, &session, GET, json!({"artifact_number": 9})).await);
    assert!(error.starts_with("artifact_not_found:"), "{error}");
    let error = message(call(&env.tools, &session, LIST, json!({"commit_oid": "main"})).await);
    assert!(error.starts_with("invalid_request:"), "{error}");
}

#[tokio::test]
async fn body_pages_rebuild_a_multibyte_body_exactly() {
    let body = format!("é漢\"\\\n🎉\u{1} ![x]({ASSET})\n").repeat(4000);
    let env = env_with(pr_with([artifact(7, &body)])).await;
    let session = env.session().await;
    let mut rebuilt = String::new();
    let mut args = json!({"artifact_number": 7, "max_output_bytes": 65536});
    let mut pages = 0;
    loop {
        let page = call(&env.tools, &session, GET, args.clone()).await.unwrap();
        pages += 1;
        assert!(super::pr_read::encoded_len(&page) <= 65536);
        assert_eq!(page["body_bytes"], body.len());
        assert_eq!(page["attachment_urls"], json!([ASSET]));
        assert_eq!(page["body_offset"], rebuilt.len());
        rebuilt.push_str(page["body"].as_str().unwrap());
        let Some(next) = page["next_body_offset"].as_u64() else {
            assert_eq!(page["complete"], true);
            break;
        };
        assert_eq!(page["complete"], false);
        args["body_offset"] = next.into();
        args["expected_body_sha256"] = page["body_sha256"].clone();
    }
    assert!(pages > 2, "{pages} pages");
    assert_eq!(rebuilt.as_bytes(), body.as_bytes());
    for hit in artifact_hits(&env) {
        assert!(versioned(&hit));
        assert_eq!(param(&hit, "per_page"), Some(1));
        assert!(hit.route().ends_with("/pulls/7/artifacts/7"));
    }
}

#[tokio::test]
async fn a_body_changed_between_pages_is_reported() {
    let body = "é".repeat(100_000);
    let env = env_with(pr_with([artifact(3, &body)])).await;
    let session = env.session().await;
    let args = json!({"artifact_number": 3, "max_output_bytes": 8192});
    let first = call(&env.tools, &session, GET, args.clone()).await.unwrap();
    let next = first["next_body_offset"].as_u64().unwrap();
    let mut more = args.clone();
    more["body_offset"] = next.into();
    let error = message(call(&env.tools, &session, GET, more.clone()).await);
    assert!(error.contains("expected_body_sha256"), "{error}");
    more["expected_body_sha256"] = first["body_sha256"].clone();
    more["body_offset"] = (next + 1).into();
    let error = message(call(&env.tools, &session, GET, more.clone()).await);
    assert!(error.starts_with("invalid_request:"), "{error}");
    more["body_offset"] = next.into();
    env.mock
        .world()
        .prs
        .get_mut("o/r")
        .unwrap()
        .lists
        .get_mut("artifacts")
        .unwrap()[0]["body"] = json!(format!("{body}!"));
    let error = message(call(&env.tools, &session, GET, more).await);
    assert!(error.starts_with("artifact_changed:"), "{error}");
}

/// What the fake answers for a URL.
#[derive(Clone)]
enum Answer {
    Redirect(String),
    File {
        status: u16,
        mime: &'static str,
        bytes: Vec<u8>,
        length: Option<u64>,
    },
}

fn file(mime: &'static str, bytes: Vec<u8>) -> Answer {
    answer(200, mime, bytes, true)
}

/// A file answer; `sized` says whether it sends a Content-Length.
fn answer(status: u16, mime: &'static str, bytes: Vec<u8>, sized: bool) -> Answer {
    let length = sized.then_some(bytes.len() as u64);
    Answer::File {
        status,
        mime,
        bytes,
        length,
    }
}

/// An artifact body linking `ASSET`.
fn linked() -> String {
    format!("![a]({ASSET})")
}

/// A transport that answers from a table and records every hop.
#[derive(Default)]
struct Fake {
    answers: Mutex<HashMap<String, Answer>>,
    hops: Mutex<Vec<Hop>>,
}

impl Fake {
    fn answer(&self, url: &str, answer: Answer) {
        self.answers.lock().unwrap().insert(url.into(), answer);
    }

    fn hops(&self) -> Vec<Hop> {
        self.hops.lock().unwrap().clone()
    }
}

#[async_trait]
impl DownloadTransport for Fake {
    async fn send(&self, hop: Hop) -> Result<HopResponse, String> {
        let answer = self.answers.lock().unwrap().get(hop.url.as_str()).cloned();
        self.hops.lock().unwrap().push(hop);
        let response = |status, location, content_type, content_length, bytes: Vec<u8>| {
            let chunks: Vec<Result<Vec<u8>, String>> =
                bytes.chunks(64 * 1024).map(|c| Ok(c.to_vec())).collect();
            HopResponse {
                status,
                location,
                content_type,
                content_length,
                body: stream::iter(chunks).boxed(),
            }
        };
        Ok(match answer {
            Some(Answer::Redirect(location)) => response(302, Some(location), None, None, vec![]),
            Some(Answer::File {
                status,
                mime,
                bytes,
                length,
            }) => response(status, None, Some(mime.into()), length, bytes),
            None => response(404, None, None, None, vec![]),
        })
    }
}

struct Attachments {
    env: Env,
    session: Session,
    fake: Arc<Fake>,
    tools: GithubPrTools,
}

async fn attachments(body: &str) -> Attachments {
    let env = env_with(pr_with([artifact(5, body)])).await;
    let session = env.session().await;
    let fake = Arc::new(Fake::default());
    let origin = Url::parse("https://github.com").unwrap();
    let web = GithubWeb::with_transport(Some(origin), fake.clone(), 1);
    let tools = env.tools_with_web(env.tools_access(), None, web);
    Attachments {
        env,
        session,
        fake,
        tools,
    }
}

impl Attachments {
    async fn read(&self, url: &str) -> Result<Value, harnx_toolset::ToolInvokeError> {
        let args = json!({"artifact_number": 5, "url": url});
        call(&self.tools, &self.session, ATTACHMENT, args).await
    }
}

/// The bytes and MIME type stored under `cid`.
async fn stored(env: &Env, cid: &str) -> (Vec<u8>, String) {
    let bucket = ensure_attachments_bucket(&env.js, 1).await.unwrap();
    let url = CidUrl::parse(cid).unwrap();
    get_media(&bucket, &url).await.unwrap().expect("stored")
}

/// `cid` is the canonical media URL of what's stored under it, and a worker hydrates
/// it: the hash is SHA-256 of the `data:<mime>;base64,…` URL, which hydration recomputes.
async fn assert_hydrates(env: &Env, cid: &str) {
    let (bytes, mime) = stored(env, cid).await;
    let url = CidUrl::parse(cid).unwrap();
    let CidUrl::Media { session, hash } = &url else {
        panic!("not a media URL: {cid}");
    };
    let data_url = format!(
        "data:{mime};base64,{}",
        harnx_core::crypto::base64_encode(&bytes)
    );
    assert_eq!(
        format!("cid:{hash}"),
        harnx_core::attachments::cid_for_data_url(&data_url),
        "{cid}"
    );
    let cache = tempfile::tempdir().unwrap();
    let location = harnx_runtime::nats_attachments::AttachmentLocation::new(&env.js, 1, session);
    harnx_runtime::nats_attachments::hydrate_attachment_refs(
        location,
        cache.path(),
        &[cid.to_owned()],
    )
    .await
    .unwrap_or_else(|error| panic!("{cid} doesn't hydrate: {error:#}"));
}

fn png(size: usize) -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    bytes.extend((0..size - bytes.len()).map(|i| (i % 251) as u8));
    bytes
}

#[tokio::test]
async fn an_image_is_stored_for_the_session_and_linked() {
    let one_mib = png(1024 * 1024);
    let small = png(64);
    let other = "https://github.com/user-attachments/assets/ffff-0001";
    let a = attachments(&format!("![a]({ASSET}) and ![b]({other})")).await;
    a.fake.answer(ASSET, Answer::Redirect(CDN.into()));
    a.fake.answer(CDN, file("image/png", one_mib.clone()));
    a.fake.answer(other, file("image/png", small));
    let result = a.read(ASSET).await.unwrap();
    let hops = a.fake.hops();
    assert_eq!(hops.len(), 2);
    assert_eq!(hops[0].url.as_str(), ASSET);
    assert_eq!(hops[0].bearer.as_deref(), Some("ghp_test"));
    assert_eq!(hops[1].url.as_str(), CDN);
    assert_eq!(hops[1].bearer, None, "no credential off the web origin");
    let link = &result["content"][1];
    assert_eq!(link["type"], "resource_link");
    assert_eq!(link["mimeType"], "image/png");
    assert_eq!(link["size"], one_mib.len());
    let cid = link["uri"].as_str().unwrap();
    assert!(cid.starts_with("cid:media:"), "{cid}");
    assert!(cid.contains(&a.session.session_id), "{cid}");
    let details: Value =
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(details["cid_url"], cid);
    let (bytes, mime) = stored(&a.env, cid).await;
    assert_eq!(mime, "image/png");
    assert!(bytes == one_mib, "stored bytes differ");
    assert_hydrates(&a.env, cid).await;
    let images = harnx_engine::media::extract_image_parts(&result).unwrap();
    assert_eq!(images.len(), 1);
    // A second, small image works the same way.
    let result = a.read(other).await.unwrap();
    assert_eq!(result["content"][1]["size"], 64);
}

#[tokio::test]
async fn videos_and_svg_come_back_as_cid_urls_only() {
    let video = "https://github.com/user-attachments/assets/aaaa-0002";
    let a = attachments(&format!("{ASSET}\n{video}")).await;
    let svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>".to_vec();
    a.fake.answer(ASSET, file("image/svg+xml", svg.clone()));
    let mp4 = b"\0\0\0\x18ftypmp42rest-of-video".to_vec();
    a.fake.answer(video, file("video/mp4", mp4.clone()));
    for (url, mime, bytes) in [(ASSET, "image/svg+xml", svg), (video, "video/mp4", mp4)] {
        let result = a.read(url).await.unwrap();
        assert!(result.get("content").is_none(), "{result}");
        assert_eq!(result["mime_type"], mime);
        assert_eq!(result["size"], bytes.len());
        let images = harnx_engine::media::extract_image_parts(&result).unwrap();
        assert!(
            images.is_empty(),
            "{mime} must not reach the model as an image"
        );
        let cid = result["cid_url"].as_str().unwrap();
        let (stored, stored_mime) = stored(&a.env, cid).await;
        assert_eq!((stored, stored_mime.as_str()), (bytes, mime));
        assert_hydrates(&a.env, cid).await;
    }
}

#[tokio::test]
async fn urls_outside_the_artifact_download_nothing() {
    let a = attachments(&linked()).await;
    for url in [
        "https://github.com/user-attachments/assets/not-in-body",
        "http://github.com/user-attachments/assets/0a1b2c3d-4e5f",
        "https://evil.example/user-attachments/assets/0a1b2c3d-4e5f",
    ] {
        a.env.mock.clear();
        let error = message(a.read(url).await);
        assert!(error.starts_with("attachment_not_in_artifact:"), "{error}");
        assert_eq!(artifact_hits(&a.env).len(), 1, "the artifact is still read");
    }
    assert!(a.fake.hops().is_empty());
}

#[tokio::test]
async fn redirects_are_checked_and_bounded() {
    let a = attachments(&linked()).await;
    for (target, refused) in [
        ("https://evil.example/x", "evil.example"),
        ("http://objects.githubusercontent.com/x", "not HTTPS"),
    ] {
        a.fake.hops.lock().unwrap().clear();
        a.fake.answer(ASSET, Answer::Redirect(target.into()));
        let error = message(a.read(ASSET).await);
        assert!(error.starts_with("attachment_unavailable:"), "{error}");
        assert!(error.contains(refused), "{error}");
        assert_eq!(a.fake.hops().len(), 1, "the refused hop is never sent");
    }
    // Five redirects are followed; a sixth is refused.
    let hop = |n: usize| format!("https://objects.githubusercontent.com/hop/{n}");
    a.fake.answer(ASSET, Answer::Redirect(hop(1)));
    for n in 1..5 {
        a.fake.answer(&hop(n), Answer::Redirect(hop(n + 1)));
    }
    a.fake.answer(&hop(5), file("image/png", png(32)));
    a.fake.hops.lock().unwrap().clear();
    a.read(ASSET).await.unwrap();
    assert_eq!(a.fake.hops().len(), 6);
    a.fake.answer(&hop(5), Answer::Redirect(hop(6)));
    a.fake.answer(&hop(6), file("image/png", png(32)));
    a.fake.hops.lock().unwrap().clear();
    let error = message(a.read(ASSET).await);
    assert!(error.contains("more than 5 redirects"), "{error}");
    assert_eq!(a.fake.hops().len(), 6);
}

#[tokio::test]
async fn large_unauthorized_and_unsupported_files_are_refused() {
    let a = attachments(&linked()).await;
    let too_big = png(MAX_ATTACHMENT_BYTES + 1);
    a.fake.answer(ASSET, file("image/png", too_big.clone()));
    let error = message(a.read(ASSET).await);
    assert!(error.starts_with("attachment_too_large:"), "{error}");
    // Without a length the stream itself is cut off.
    a.fake
        .answer(ASSET, answer(200, "image/png", too_big, false));
    let error = message(a.read(ASSET).await);
    assert!(error.starts_with("attachment_too_large:"), "{error}");
    a.fake
        .answer(ASSET, answer(403, "text/html", vec![], false));
    let error = message(a.read(ASSET).await);
    assert!(
        error.starts_with("attachment_unavailable:") && error.contains("403"),
        "{error}"
    );
    a.fake
        .answer(ASSET, file("application/zip", b"PK\x03\x04".to_vec()));
    let error = message(a.read(ASSET).await);
    assert!(error.starts_with("attachment_unsupported_type:"), "{error}");
}

#[tokio::test]
async fn without_a_web_origin_attachments_are_unavailable() {
    let env = env_with(pr_with([artifact(5, ASSET)])).await;
    let session = env.session().await;
    let fake = Arc::new(Fake::default());
    let web = GithubWeb::with_transport(None, fake.clone(), 1);
    let tools = env.tools_with_web(env.tools_access(), None, web);
    let args = json!({"artifact_number": 5, "url": ASSET});
    let error = message(call(&tools, &session, ATTACHMENT, args).await);
    assert!(error.starts_with("attachments_unavailable:"), "{error}");
    assert!(error.contains("HARNX_GITHUB_WEB_URL"), "{error}");
    assert!(fake.hops().is_empty());
}
