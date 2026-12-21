// SPDX-License-Identifier: MIT OR Apache-2.0

//! The primary-origin preview redirect and the attachment listener, with both
//! listeners running in process and the attachment clock injected.

use std::{
    net::SocketAddr,
    path::PathBuf,
    sync::{atomic::AtomicU64, atomic::Ordering, Arc},
    time::Duration,
};

use anyhow::{Context, Result};
use bytes::Bytes;
use harnx_blob_store::media::{delete_media_prefix, ensure_attachments_bucket, put_media};
use harnx_core::{
    access_rules::AccessRules,
    cid_url::{CidUrl, SessionRef},
};
use harnx_runtime::{
    config::{ConfigLock, NatsRouting},
    nats_session_metadata::{SessionInitializer, SessionMetadata, SessionMetadataStore},
};
use http::{header, StatusCode};
use http_body_util::{BodyExt, Full};
use reqwest::{redirect::Policy, Client, Method, Response};

use crate::{
    attachment_origin::{
        encode_cid, AttachmentClock, AttachmentOrigin, ATTACHMENT_HEADERS, TOKEN_LIFETIME_SECS,
    },
    cid::{preview_allowed_on_primary, CID_CONTENT_SECURITY_POLICY},
    test_support::TestConfigSandbox,
    Server, ServerHandle,
};

const CLUSTER: &str = "attachment-test";
const SECRET: &str = "0123456789abcdef0123456789abcdef-attachment-secret";
const BASE: &str = "http://127.0.0.1/";
const PUBLIC: &str = "http://localhost/";
const NOW: u64 = 1_800_000_000;
const HTML_BYTES: &[u8] = b"<!doctype html><script>localStorage.x = 1</script>";
const RULES: &str = "rules:\n  - agents: [plain]\n    scopes: [prompt]\n    users: [alice, bob]\n";

struct Blobs {
    html: CidUrl,
    html_upper: CidUrl,
    svg: CidUrl,
    pdf: CidUrl,
    octet: CidUrl,
    png: CidUrl,
    markdown: CidUrl,
    missing: CidUrl,
}

impl Blobs {
    fn all(&self) -> [&CidUrl; 8] {
        [
            &self.html,
            &self.html_upper,
            &self.svg,
            &self.pdf,
            &self.octet,
            &self.png,
            &self.markdown,
            &self.missing,
        ]
    }
}

// qual:allow(srp, god_struct) reason: "test fixture holding the broker, both servers and the client each test needs"
struct Fixture {
    _nats: harnx_test_bins::NatsServerHandle,
    _sandbox: TestConfigSandbox,
    jetstream: async_nats::jetstream::Context,
    /// The same configuration without an attachment origin, for "unchanged"
    /// comparisons.
    plain_server: Server,
    server: Arc<Server>,
    handle: Option<ServerHandle>,
    primary: SocketAddr,
    attachments: SocketAddr,
    clock: Arc<AtomicU64>,
    client: Client,
    blobs: Blobs,
}

fn media(session: &SessionRef, digit: char) -> CidUrl {
    CidUrl::Media {
        session: session.clone(),
        hash: std::iter::repeat_n(digit, 64).collect(),
    }
}

async fn fixture(rules_on: bool, public_url: &str) -> Result<Option<Fixture>> {
    harnx_core::require_nextest();
    let Some(nats) = harnx_test_bins::spawn_nats_server().await? else {
        return Ok(None);
    };
    let sandbox = TestConfigSandbox::new();
    sandbox.write_nats_server(CLUSTER, &format!("url: {}\n", nats.url()));
    let mut config = sandbox.config();
    config.nats_routing = NatsRouting::Cluster(CLUSTER.to_string());
    config.serve_user_id_sources = vec!["x-user".to_string()];
    let jetstream = config.nats_jetstream(CLUSTER).await?;

    let session = SessionRef::new(Some("plain".to_string()), "attachtest".to_string())?;
    if rules_on {
        SessionMetadataStore::ensure(&jetstream, 1)
            .await?
            .create(&SessionMetadata::new(
                &session.session_id,
                SessionInitializer::named("plain", Default::default()).with_user_id("alice"),
            ))
            .await?;
    }
    let blobs = Blobs {
        html: media(&session, 'a'),
        html_upper: media(&session, 'b'),
        svg: media(&session, 'c'),
        pdf: media(&session, 'd'),
        octet: media(&session, 'e'),
        png: media(&session, 'f'),
        markdown: media(&session, '1'),
        missing: media(&session, '9'),
    };
    let store = ensure_attachments_bucket(&jetstream, 1).await?;
    for (url, bytes, mime) in [
        (&blobs.html, HTML_BYTES, "text/html"),
        (&blobs.html_upper, HTML_BYTES, "TEXT/HTML; charset=utf-8"),
        (&blobs.svg, b"<svg/>".as_slice(), "image/svg+xml"),
        (&blobs.pdf, b"%PDF-1.7".as_slice(), "application/pdf"),
        (
            &blobs.octet,
            b"\x00\x01".as_slice(),
            "application/octet-stream",
        ),
        (&blobs.png, b"png bytes".as_slice(), "image/png"),
        (&blobs.markdown, b"# Notes".as_slice(), "text/markdown"),
    ] {
        put_media(&store, url, bytes, mime).await?;
    }

    let rules = rules_on.then(|| Arc::new(AccessRules::from_yaml(RULES).unwrap()));
    let config = Arc::new(ConfigLock::new(config));
    let (clock_source, clock) = AttachmentClock::manual(NOW);
    let primary_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let attachment_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let primary = primary_listener.local_addr()?;
    let attachments = attachment_listener.local_addr()?;
    let origin =
        AttachmentOrigin::new(BASE, attachments, public_url, SECRET)?.with_clock(clock_source);
    let plain_server =
        Server::new_with_access_rules(&config, PathBuf::from("web-assets"), rules.clone())?;
    let server = Arc::new(Server::new_with_attachment_origin(
        &config,
        PathBuf::from("web-assets"),
        rules,
        Some(origin),
    )?);
    let handle = Arc::clone(&server)
        .run_with_attachments(
            primary_listener,
            Some(attachment_listener),
            Duration::from_secs(5),
        )
        .await?;
    Ok(Some(Fixture {
        _nats: nats,
        _sandbox: sandbox,
        jetstream,
        plain_server,
        server,
        handle: Some(handle),
        primary,
        attachments,
        clock,
        client: Client::builder()
            .redirect(Policy::none())
            .no_proxy()
            .build()?,
        blobs,
    }))
}

impl Fixture {
    fn origin(&self) -> &AttachmentOrigin {
        self.server.attachment_origin().expect("origin configured")
    }

    fn primary_url(&self, url: &CidUrl, query: &str) -> String {
        format!(
            "http://{}/v1/cid/{}{query}",
            self.primary,
            encode_cid(&url.to_string())
        )
    }

    async fn primary(&self, url: &CidUrl, query: &str, user: Option<&str>) -> Result<Response> {
        let mut request = self.client.get(self.primary_url(url, query));
        if let Some(user) = user {
            request = request.header("x-user", user);
        }
        Ok(request.send().await?)
    }

    /// The attachment-listener URL for a `Location` minted against [`BASE`].
    fn listener_url(&self, location: &str) -> String {
        let path = location
            .strip_prefix(BASE)
            .unwrap_or_else(|| panic!("{location} should start with {BASE}"));
        format!("http://{}/{path}", self.attachments)
    }

    /// Redirect a preview on the primary origin and return the `Location`.
    async fn signed_location(&self, url: &CidUrl, user: Option<&str>) -> Result<String> {
        let response = self.primary(url, "?preview=2", user).await?;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        Ok(location(&response))
    }

    async fn attachment(&self, method: Method, url: &str) -> Result<Response> {
        Ok(self.client.request(method, url).send().await?)
    }

    fn set_now(&self, now: u64) {
        self.clock.store(now, Ordering::SeqCst);
    }
}

fn location(response: &Response) -> String {
    response.headers()[header::LOCATION]
        .to_str()
        .unwrap()
        .to_string()
}

/// `(exp, sig, encoded-cid)` of a signed attachment URL.
fn token_parts(url: &str) -> (u64, String, String) {
    let path = url.split("/v1/cid/").nth(1).expect("signed path");
    let mut parts = path.splitn(3, '/');
    let exp = parts.next().unwrap().parse().unwrap();
    let sig = parts.next().unwrap().to_string();
    let cid = parts.next().unwrap().to_string();
    (exp, sig, cid)
}

/// Exactly the attachment-listener header set and no CORS.
fn assert_attachment_headers(response: &Response) {
    for (name, value) in ATTACHMENT_HEADERS {
        let values: Vec<_> = response.headers().get_all(name).iter().collect();
        assert_eq!(values, [value], "{name} on {}", response.url());
    }
    assert!(!response.headers()[header::CONTENT_SECURITY_POLICY]
        .to_str()
        .unwrap()
        .contains("sandbox"));
    assert_no_cors(response);
}

fn assert_no_cors(response: &Response) {
    for (name, _) in response.headers() {
        assert!(
            !name.as_str().starts_with("access-control-"),
            "{name} on {}",
            response.url()
        );
    }
}

async fn assert_not_found(response: Response) -> Result<()> {
    assert_eq!(
        response.status(),
        StatusCode::NOT_FOUND,
        "{}",
        response.url()
    );
    assert!(!response.headers().contains_key(header::LOCATION));
    assert_attachment_headers(&response);
    Ok(())
}

#[test]
fn attachment_preview_allowlist_keeps_only_known_safe_types_on_primary() {
    for safe in [
        "image/png",
        "image/jpeg",
        "IMAGE/GIF",
        "image/webp",
        "text/plain",
        "text/markdown; charset=utf-8",
        "text/x-rust",
        "text/css",
        "application/json",
        "application/ld+json",
        "application/xml",
        "application/yaml",
        "application/x-yaml",
        "application/toml",
    ] {
        assert!(preview_allowed_on_primary(safe), "{safe}");
    }
    for risky in [
        "text/html",
        "TEXT/HTML; charset=utf-8",
        " text/html ",
        "image/svg+xml",
        "application/pdf",
        "application/octet-stream",
        "application/xhtml+xml",
        "application/javascript",
        "image/bmp",
        "",
        "unknown",
    ] {
        assert!(!preview_allowed_on_primary(risky), "{risky}");
    }
}

#[test]
fn attachment_host_check_uses_uri_authority_and_rejects_conflicts() {
    let origin =
        AttachmentOrigin::new(BASE, "127.0.0.1:8001".parse().unwrap(), PUBLIC, SECRET).unwrap();
    let request = |uri: &str, host: Option<&str>| {
        let mut builder = hyper::Request::builder().uri(uri);
        if let Some(host) = host {
            builder = builder.header(header::HOST, host);
        }
        builder.body(()).unwrap()
    };
    let check = |uri, host| crate::attachment_origin::host_matches(&request(uri, host), &origin);
    // Host header, port ignored.
    assert!(check("/v1/cid/x", Some("127.0.0.1:8001")));
    assert!(check("/v1/cid/x", Some("127.0.0.1")));
    // HTTP/2 :authority (or absolute-form) with no Host header.
    assert!(check("http://127.0.0.1:9999/v1/cid/x", None));
    assert!(!check("http://localhost:9999/v1/cid/x", None));
    // Both present and agreeing, case-insensitively.
    assert!(check("http://127.0.0.1/v1/cid/x", Some("127.0.0.1:1")));
    // Both present and disagreeing, either way round.
    assert!(!check("http://127.0.0.1/v1/cid/x", Some("localhost")));
    assert!(!check("http://localhost/v1/cid/x", Some("127.0.0.1")));
    // Wrong, missing or unparsable host.
    assert!(!check("/v1/cid/x", Some("localhost:8001")));
    assert!(!check("/v1/cid/x", Some("127.0.0.1.evil.example")));
    assert!(!check("/v1/cid/x", None));
    assert!(!check("/v1/cid/x", Some("bad host")));
    // Userinfo in either authority, even when the host itself matches.
    assert!(!check("/v1/cid/x", Some("evil@127.0.0.1")));
    assert!(!check("http://evil@127.0.0.1/v1/cid/x", None));
    assert!(!check("http://evil@127.0.0.1/v1/cid/x", Some("127.0.0.1")));
    // More than one Host header, even if each matches.
    let twice = hyper::Request::builder()
        .uri("/v1/cid/x")
        .header(header::HOST, "127.0.0.1")
        .header(header::HOST, "127.0.0.1")
        .body(())
        .unwrap();
    assert!(!crate::attachment_origin::host_matches(&twice, &origin));

    let named = AttachmentOrigin::new(
        "https://Harnx-Files.example/",
        "127.0.0.1:8001".parse().unwrap(),
        "https://harnx.example/",
        SECRET,
    )
    .unwrap();
    assert!(crate::attachment_origin::host_matches(
        &request("/", Some("HARNX-FILES.EXAMPLE:443")),
        &named
    ));
    assert!(crate::attachment_origin::host_matches(
        &request("https://harnx-files.EXAMPLE/", None),
        &named
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn attachment_primary_preview_of_risky_types_redirects_with_uncached_headers() -> Result<()> {
    for rules_on in [true, false] {
        let Some(f) = fixture(rules_on, PUBLIC).await? else {
            return Ok(());
        };
        let b = &f.blobs;
        for (url, query) in [
            (&b.html, "?preview"),
            (&b.html, "?preview=2"),
            (&b.html_upper, "?preview=2"),
            (&b.svg, "?preview=2"),
            (&b.pdf, "?preview=2"),
            (&b.octet, "?preview=2"),
        ] {
            let response = f.primary(url, query, Some("alice")).await?;
            assert_eq!(response.status(), StatusCode::SEE_OTHER, "{url}{query}");
            let location = location(&response);
            assert!(
                location.starts_with(&format!("{BASE}v1/cid/")),
                "{location}"
            );
            let (exp, _, encoded) = token_parts(&location);
            assert_eq!(exp, NOW + TOKEN_LIFETIME_SECS);
            assert_eq!(encoded, encode_cid(&url.to_string()));
            assert_eq!(
                response.headers()[header::CACHE_CONTROL],
                "private, no-store"
            );
            assert_eq!(response.headers()["referrer-policy"], "no-referrer");
            assert!(response.bytes().await?.is_empty());
        }
    }
    Ok(())
}

/// A primary-origin response with any `Date` header dropped, for comparing
/// servers with and without an attachment origin.
async fn direct_get(server: &Server, path: &str) -> Result<(StatusCode, http::HeaderMap, Bytes)> {
    let request = hyper::Request::get(path)
        .header("x-user", "alice")
        .body(Full::new(Bytes::new()))?;
    let response = server.get_cid_blob(request).await?;
    let status = response.status();
    let mut headers = response.headers().clone();
    headers.remove(header::DATE);
    Ok((
        status,
        headers,
        response.into_body().collect().await?.to_bytes(),
    ))
}

/// The expired-link bounce lands on a server without an attachment origin
/// during a rollout or rollback: it must get a sandboxed download, never
/// inline HTML. With an origin, it redirects like `?preview=2`.
#[tokio::test(flavor = "multi_thread")]
async fn attachment_refresh_query_fails_closed_without_an_origin() -> Result<()> {
    let Some(f) = fixture(false, PUBLIC).await? else {
        return Ok(());
    };
    let path = format!(
        "/v1/cid/{}?preview=refresh",
        encode_cid(&f.blobs.html.to_string())
    );
    let (status, headers, body) = direct_get(&f.plain_server, &path).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_DISPOSITION], "attachment");
    assert_eq!(
        headers[header::CONTENT_SECURITY_POLICY],
        CID_CONTENT_SECURITY_POLICY
    );
    assert_eq!(body.as_ref(), HTML_BYTES);

    let (status, headers, _) = direct_get(&f.server, &path).await?;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(headers[header::LOCATION]
        .to_str()?
        .starts_with("http://127.0.0.1/v1/cid/"));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn attachment_safe_previews_and_downloads_are_unchanged_on_primary() -> Result<()> {
    let Some(f) = fixture(false, PUBLIC).await? else {
        return Ok(());
    };
    let b = &f.blobs;
    for (url, query) in [
        (&b.png, "?preview=2"),
        (&b.markdown, "?preview=2"),
        (&b.html, ""),
        (&b.html, "?preview=3"),
        (&b.pdf, ""),
    ] {
        let path = format!("/v1/cid/{}{query}", encode_cid(&url.to_string()));
        let with_origin = direct_get(&f.server, &path).await?;
        let without_origin = direct_get(&f.plain_server, &path).await?;
        assert_eq!(with_origin, without_origin, "{path}");
        assert_eq!(with_origin.0, StatusCode::OK, "{path}");
        assert!(!with_origin.1.contains_key(header::LOCATION));
    }
    // Spot-check the shapes the comparison above preserves.
    let png = f.primary(&b.png, "?preview=2", None).await?;
    assert_eq!(png.status(), StatusCode::OK);
    assert_eq!(png.headers()[header::CONTENT_TYPE], "image/png");
    assert_eq!(png.headers()[header::CONTENT_DISPOSITION], "inline");
    assert_eq!(png.bytes().await?.as_ref(), b"png bytes");
    let markdown = f.primary(&b.markdown, "?preview=2", None).await?;
    assert_eq!(markdown.status(), StatusCode::OK);
    assert_eq!(markdown.headers()[header::CONTENT_TYPE], "text/markdown");
    assert_eq!(
        markdown.headers()[header::CONTENT_SECURITY_POLICY],
        CID_CONTENT_SECURITY_POLICY
    );
    let html = f.primary(&b.html, "", None).await?;
    assert_eq!(html.status(), StatusCode::OK);
    assert_eq!(html.headers()[header::CONTENT_DISPOSITION], "attachment");
    assert_eq!(
        html.headers()[header::CONTENT_SECURITY_POLICY],
        CID_CONTENT_SECURITY_POLICY
    );
    assert_eq!(html.bytes().await?.as_ref(), HTML_BYTES);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn attachment_primary_denied_or_missing_cid_mints_no_link() -> Result<()> {
    let Some(f) = fixture(true, PUBLIC).await? else {
        return Ok(());
    };
    for query in ["?preview", "?preview=2"] {
        let bob = f.primary(&f.blobs.html, query, Some("bob")).await?;
        assert_eq!(bob.status(), StatusCode::NOT_FOUND);
        assert!(!bob.headers().contains_key(header::LOCATION));
        let anonymous = f.primary(&f.blobs.html, query, None).await?;
        assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
        assert!(!anonymous.headers().contains_key(header::LOCATION));
        let missing = f.primary(&f.blobs.missing, query, Some("alice")).await?;
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
        assert!(!missing.headers().contains_key(header::LOCATION));
    }
    Ok(())
}

fn assert_html_has_csp(response: &Response, context: &str) {
    let html = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.to_ascii_lowercase().contains("text/html"));
    assert!(
        !html
            || response
                .headers()
                .contains_key(header::CONTENT_SECURITY_POLICY),
        "{context}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn attachment_primary_never_serves_html_without_csp() -> Result<()> {
    for rules_on in [true, false] {
        let Some(f) = fixture(rules_on, PUBLIC).await? else {
            return Ok(());
        };
        for url in f.blobs.all() {
            for query in [
                "",
                "?preview",
                "?preview=2",
                "?preview=3",
                "?preview=refresh",
            ] {
                for user in [Some("alice"), Some("bob"), None] {
                    let response = f.primary(url, query, user).await?;
                    assert_html_has_csp(&response, &format!("{url}{query} as {user:?}"));
                }
            }
        }
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn attachment_listener_serves_signed_link_without_identity() -> Result<()> {
    let Some(f) = fixture(true, PUBLIC).await? else {
        return Ok(());
    };
    for (url, bytes, mime) in [
        (&f.blobs.html, HTML_BYTES, "text/html"),
        (&f.blobs.html_upper, HTML_BYTES, "TEXT/HTML; charset=utf-8"),
        (&f.blobs.pdf, b"%PDF-1.7".as_slice(), "application/pdf"),
    ] {
        let target = f.listener_url(&f.signed_location(url, Some("alice")).await?);
        // A fresh client: no identity, no cookies.
        let fresh = Client::builder()
            .redirect(Policy::none())
            .no_proxy()
            .build()?;
        let response = fresh.get(&target).send().await?;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CONTENT_TYPE], mime);
        assert_eq!(response.headers()[header::CONTENT_DISPOSITION], "inline");
        assert_attachment_headers(&response);
        let get_headers = response.headers().clone();
        assert_eq!(response.bytes().await?.as_ref(), bytes);

        let head = fresh.head(&target).send().await?;
        assert_eq!(head.status(), StatusCode::OK);
        assert_attachment_headers(&head);
        for name in [
            header::CONTENT_TYPE,
            header::CONTENT_DISPOSITION,
            header::CONTENT_LENGTH,
        ] {
            assert_eq!(head.headers().get(&name), get_headers.get(&name), "{name}");
        }
        assert!(head.bytes().await?.is_empty());
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn attachment_listener_expired_link_redirects_to_primary_preview() -> Result<()> {
    for (public, expected_prefix) in [
        (PUBLIC, "http://localhost"),
        ("https://harnx.example/app/", "https://harnx.example/app"),
        ("https://harnx.example/app", "https://harnx.example/app"),
    ] {
        let Some(f) = fixture(false, public).await? else {
            return Ok(());
        };
        let url = &f.blobs.html;
        let target = f.listener_url(&f.signed_location(url, None).await?);
        let (exp, _, _) = token_parts(&target);

        f.set_now(exp);
        let at_expiry = f.attachment(Method::GET, &target).await?;
        assert_eq!(at_expiry.status(), StatusCode::OK);

        f.set_now(exp + 1);
        for method in [Method::GET, Method::HEAD] {
            let expired = f.attachment(method, &target).await?;
            assert_eq!(expired.status(), StatusCode::SEE_OTHER);
            assert_eq!(
                location(&expired),
                format!(
                    "{expected_prefix}/v1/cid/{}?preview=refresh",
                    encode_cid(&url.to_string())
                )
            );
            assert_attachment_headers(&expired);
            assert!(expired.bytes().await?.is_empty());
        }
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn attachment_expired_link_recovery_round_trip_reauthorizes_on_primary() -> Result<()> {
    let Some(f) = fixture(true, PUBLIC).await? else {
        return Ok(());
    };
    let url = &f.blobs.html;
    let target = f.listener_url(&f.signed_location(url, Some("alice")).await?);
    let (exp, _, _) = token_parts(&target);
    let later = exp + 1;
    f.set_now(later);

    let expired = f.attachment(Method::GET, &target).await?;
    assert_eq!(expired.status(), StatusCode::SEE_OTHER);
    let refresh = location(&expired);
    let path = refresh
        .strip_prefix("http://localhost")
        .expect("public URL");
    let primary = format!("http://{}{path}", f.primary);

    let fresh = f
        .client
        .get(&primary)
        .header("x-user", "alice")
        .send()
        .await?;
    assert_eq!(fresh.status(), StatusCode::SEE_OTHER);
    let renewed = location(&fresh);
    let (new_exp, _, _) = token_parts(&renewed);
    assert_eq!(new_exp, later + TOKEN_LIFETIME_SECS);
    assert!(new_exp > later);
    let served = f.attachment(Method::GET, &f.listener_url(&renewed)).await?;
    assert_eq!(served.status(), StatusCode::OK);
    assert_eq!(served.bytes().await?.as_ref(), HTML_BYTES);

    let bob = f
        .client
        .get(&primary)
        .header("x-user", "bob")
        .send()
        .await?;
    assert_eq!(bob.status(), StatusCode::NOT_FOUND);
    assert!(!bob.headers().contains_key(header::LOCATION));
    let anonymous = f.client.get(&primary).send().await?;
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
    assert!(!anonymous.headers().contains_key(header::LOCATION));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn attachment_listener_rejects_tampered_and_malformed_tokens() -> Result<()> {
    let Some(f) = fixture(false, PUBLIC).await? else {
        return Ok(());
    };
    let target = f.listener_url(&f.signed_location(&f.blobs.html, None).await?);
    let (exp, sig, encoded) = token_parts(&target);
    let root = format!("http://{}/v1/cid", f.attachments);
    let flipped = {
        let mut chars: Vec<char> = sig.chars().collect();
        chars[0] = if chars[0] == 'A' { 'B' } else { 'A' };
        chars.into_iter().collect::<String>()
    };
    let other_cid = encode_cid(&f.blobs.png.to_string());
    let cases = [
        format!("{root}/{exp}/{flipped}/{encoded}"),
        format!("{root}/{}/{sig}/{encoded}", exp + 1),
        format!("{root}/{}/{sig}/{encoded}", exp - 1),
        format!("{root}/+{exp}/{sig}/{encoded}"),
        format!("{root}/0{exp}/{sig}/{encoded}"),
        format!("{root}/{exp}/{sig}/{other_cid}"),
        format!("{root}/{exp}/{sig}=/{encoded}"),
        format!("{root}/{exp}/!!!/{encoded}"),
        format!("{root}/{exp}//{encoded}"),
        format!("{root}/{exp}/{sig}/not-a-cid"),
        format!("{root}/{exp}/{sig}"),
        format!("{root}/{exp}"),
        format!("{root}/"),
        format!("{root}/abc/def/ghi"),
        format!("{root}/99999999999999999999999/{sig}/{encoded}"),
    ];
    for now in [NOW, exp + 1] {
        // At exp + 1 the untampered token is expired: tampering still wins.
        f.set_now(now);
        for case in &cases {
            assert_not_found(f.attachment(Method::GET, case).await?).await?;
        }
    }
    // The untampered link still works.
    f.set_now(NOW);
    assert_eq!(
        f.attachment(Method::GET, &target).await?.status(),
        StatusCode::OK
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn attachment_listener_valid_link_to_deleted_blob_returns_not_found() -> Result<()> {
    let Some(f) = fixture(false, PUBLIC).await? else {
        return Ok(());
    };
    let target = f.listener_url(&f.signed_location(&f.blobs.html, None).await?);
    assert_eq!(
        f.attachment(Method::GET, &target).await?.status(),
        StatusCode::OK
    );
    assert!(delete_media_prefix(&f.jetstream, "").await? > 0);
    assert_not_found(f.attachment(Method::GET, &target).await?).await?;
    // A signed link for a CID that never existed fails the same way.
    let never = f.listener_url(&f.origin().signed_url(&f.blobs.missing));
    assert_not_found(f.attachment(Method::GET, &never).await?).await
}

#[tokio::test(flavor = "multi_thread")]
async fn attachment_listener_rejects_wrong_host_other_methods_and_paths() -> Result<()> {
    let Some(f) = fixture(false, PUBLIC).await? else {
        return Ok(());
    };
    let target = f.listener_url(&f.signed_location(&f.blobs.html, None).await?);

    for host in ["localhost", "LOCALHOST:1", "evil.example", "127.0.0.2"] {
        let response = f
            .client
            .get(&target)
            .header(header::HOST, host)
            .send()
            .await?;
        assert_not_found(response).await?;
    }
    let right_host = f
        .client
        .get(&target)
        .header(header::HOST, format!("127.0.0.1:{}", f.attachments.port()))
        .send()
        .await?;
    assert_eq!(right_host.status(), StatusCode::OK);

    for method in [Method::POST, Method::PUT, Method::DELETE, Method::OPTIONS] {
        let response = f.attachment(method.clone(), &target).await?;
        assert_eq!(
            response.status(),
            StatusCode::METHOD_NOT_ALLOWED,
            "{method}"
        );
        assert_eq!(response.headers()[header::ALLOW], "GET, HEAD");
        assert!(!response.headers().contains_key(header::LOCATION));
        assert_attachment_headers(&response);
    }

    let root = format!("http://{}", f.attachments);
    for path in [
        "/",
        "/index.html",
        "/v1/agents",
        "/v1/agents/plain/sessions",
        "/v1/models",
        "/v1/cid",
        "/v1/embeddings",
    ] {
        for method in [Method::GET, Method::POST] {
            assert_not_found(f.attachment(method, &format!("{root}{path}")).await?).await?;
        }
    }
    // A CORS preflight-style request gets no CORS headers either.
    let preflight = f
        .client
        .request(Method::OPTIONS, format!("{root}/v1/agents"))
        .header(header::ORIGIN, "http://localhost")
        .header(header::ACCESS_CONTROL_REQUEST_METHOD, "GET")
        .send()
        .await?;
    assert_not_found(preflight).await
}

#[tokio::test(flavor = "multi_thread")]
async fn attachment_listener_shuts_down_with_the_primary() -> Result<()> {
    let Some(mut f) = fixture(false, PUBLIC).await? else {
        return Ok(());
    };
    for address in [f.primary, f.attachments] {
        tokio::net::TcpStream::connect(address)
            .await
            .with_context(|| format!("{address} accepts before shutdown"))?;
    }
    f.handle.take().expect("running").shutdown().await?;
    for address in [f.primary, f.attachments] {
        assert!(
            tokio::net::TcpStream::connect(address).await.is_err(),
            "{address} still accepts connections after shutdown"
        );
    }
    Ok(())
}
