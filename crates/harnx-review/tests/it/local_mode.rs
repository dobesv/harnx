// SPDX-License-Identifier: MIT OR Apache-2.0

mod delivery;
mod plan_api;
mod plan_source;
pub(crate) mod process;
mod tools;

use crate::{
    fixtures::TOKEN,
    nats_auth::fixture::{body, call, headers, AuthFixture, SERVICE_USER_ID},
};
use axum::{
    http::{header, HeaderMap, Method, StatusCode},
    Router,
};
use harnx_nats_common::connect::NatsEndpoint;
use harnx_review::{
    auth::config::OAuthProvider,
    github::{Endpoints, RepoContext},
    local::{CacheLocation, Identity, LocalRuntime, LocalSettings},
    reviews::{api::ReviewApi, ReviewPolicy, ReviewStore},
    Service,
};
use serde_json::{json, Value};
use std::{path::PathBuf, sync::atomic::Ordering, sync::Arc, time::Duration};

const COMPARE: &str = "/api/compare?owner=owner&repo=repo&base=main&head=feature%2Fname";

struct Local {
    runtime: Arc<LocalRuntime>,
    app: Router,
    _listener: tokio::net::TcpListener,
}

impl Local {
    async fn start(f: &AuthFixture, cache: CacheLocation, token: Option<PathBuf>) -> Self {
        Self::start_with(f, cache, token, Duration::from_secs(10)).await
    }
    async fn start_with(
        f: &AuthFixture,
        cache: CacheLocation,
        token_file: Option<PathBuf>,
        probe_timeout: Duration,
    ) -> Self {
        let settings = settings(f, cache, token_file, probe_timeout);
        let (runtime, listener) = LocalRuntime::start(settings).await.unwrap();
        let app = runtime.router();
        Self {
            runtime,
            app,
            _listener: listener,
        }
    }
    async fn try_start(f: &AuthFixture, cache: CacheLocation) -> anyhow::Result<Self> {
        let settings = settings(f, cache, token_file(f), Duration::from_secs(10));
        let (runtime, listener) = LocalRuntime::start(settings).await?;
        let app = runtime.router();
        Ok(Self {
            runtime,
            app,
            _listener: listener,
        })
    }

    fn host(&self) -> String {
        self.runtime.addr.to_string()
    }
    fn base(&self) -> String {
        format!("http://{}/", self.runtime.addr)
    }
    fn read_headers(&self) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, self.host().parse().unwrap());
        headers
    }
    fn write_headers(&self) -> HeaderMap {
        let mut headers = self.read_headers();
        headers.insert(
            header::ORIGIN,
            format!("http://{}", self.host()).parse().unwrap(),
        );
        headers.insert(
            "x-csrf-token",
            self.runtime.access.guard.csrf_token().parse().unwrap(),
        );
        headers
    }
    async fn get(&self, path: &str) -> (StatusCode, Value) {
        let response = call(&self.app, Method::GET, path, &self.read_headers(), None).await;
        let status = response.status();
        (status, body(response).await)
    }
    async fn send(
        &self,
        method: Method,
        path: &str,
        headers: &HeaderMap,
        value: Value,
    ) -> (StatusCode, Value) {
        let response = call(&self.app, method, path, headers, Some(value)).await;
        let status = response.status();
        (status, body(response).await)
    }
    async fn ready(&self) {
        assert!(matches!(
            self.runtime.access.settled().await,
            Identity::Ready(_)
        ));
    }
    /// Opens the comparison and adds one file comment, returning the comparison.
    async fn comment(&self, text: &str) -> Value {
        let (status, comparison) = self.get(COMPARE).await;
        assert_eq!(status, StatusCode::OK, "{comparison}");
        let file = comparison["files"][0].clone();
        let request = json!({
            "generation": comparison["review"]["review"]["generation"],
            "body": text,
            "locator": {"snapshot": comparison["snapshot"], "file": file},
            "lines": null,
        });
        let (status, review) = self
            .send(
                Method::POST,
                &review_path(&comparison, "/comments"),
                &self.write_headers(),
                request,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{review}");
        comparison
    }
}

fn review_path(comparison: &Value, suffix: &str) -> String {
    format!(
        "/api/reviews/{}/{}{suffix}",
        comparison["snapshot"]["repo"]["id"],
        comparison["snapshot"]["head_sha"].as_str().unwrap()
    )
}

fn settings(
    f: &AuthFixture,
    cache: CacheLocation,
    token_file: Option<PathBuf>,
    probe_timeout: Duration,
) -> LocalSettings {
    LocalSettings {
        addr: "127.0.0.1:0".parse().unwrap(),
        token_file,
        service: f.git.config("unused"),
        cache,
        nats: NatsEndpoint {
            url: f.config().nats_url,
            ..Default::default()
        },
        policy: ReviewPolicy::default(),
        probe_timeout,
        endpoints: Some(Endpoints::loopback_fixture(f.origin.clone(), f.git.url.clone()).unwrap()),
    }
}

fn token_file(f: &AuthFixture) -> Option<PathBuf> {
    Some(f.git.root.path().join("token"))
}

fn instances(f: &AuthFixture) -> CacheLocation {
    CacheLocation::Instances(f.git.root.path().join("cache"))
}

#[tokio::test]
async fn session_and_config_report_token_owner_and_bound_port() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let local = Local::start(&f, instances(&f), token_file(&f)).await;
    local.ready().await;
    assert_ne!(local.runtime.addr.port(), 0);

    let (status, config) = local.get("/api/config").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(config["public_base"], local.base());
    assert_eq!(config["auth_required"], false);
    let response = call(&local.app, Method::GET, "/", &local.read_headers(), None).await;
    assert_eq!(response.status(), StatusCode::OK);
    let html = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    let html = String::from_utf8(html.to_vec()).unwrap();
    assert!(
        html.contains(&format!("<base href=\"{}\"", local.base())),
        "{html}"
    );

    let (status, session) = local.get("/api/auth/session").await;
    assert_eq!(status, StatusCode::OK, "{session}");
    assert_eq!(
        session["actor"],
        json!({"github_user_id": SERVICE_USER_ID, "login": "service-owner"})
    );
    assert_eq!(
        session["csrf_token"],
        local.runtime.access.guard.csrf_token()
    );
    assert!(session["expires_at"].is_string());
}

#[tokio::test]
async fn stalled_identity_probe_serves_http_then_reports_config_error() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    f.state.hold_user.store(true, Ordering::SeqCst);
    let local = Local::start_with(
        &f,
        instances(&f),
        token_file(&f),
        Duration::from_millis(500),
    )
    .await;
    let response = call(
        &local.app,
        Method::GET,
        "/healthz",
        &local.read_headers(),
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    for path in ["/api/auth/session", COMPARE] {
        let (status, error) = local.get(path).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{path}");
        assert_eq!(error["error"], "initializing", "{path}");
    }
    assert!(matches!(
        local.runtime.access.settled().await,
        Identity::Rejected
    ));
    for path in ["/api/auth/session", COMPARE] {
        let (status, error) = local.get(path).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{path}");
        assert_eq!(error["error"], "github_identity_failed", "{path}");
        assert!(error["message"]
            .as_str()
            .unwrap()
            .contains("HARNX_REVIEW_GITHUB_TOKEN_FILE"));
    }
}

#[tokio::test]
async fn missing_token_file_starts_and_names_the_variable() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let missing = Some(f.git.root.path().join("no-such-token"));
    let local = Local::start(&f, instances(&f), missing).await;
    assert!(matches!(
        local.runtime.access.settled().await,
        Identity::TokenUnavailable
    ));
    for path in ["/api/auth/session", COMPARE] {
        let (status, error) = local.get(path).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{path}");
        assert_eq!(error["error"], "github_token_unavailable", "{path}");
        assert!(error["message"]
            .as_str()
            .unwrap()
            .contains("HARNX_REVIEW_GITHUB_TOKEN_FILE"));
    }
}

#[tokio::test]
async fn replacing_the_token_file_needs_a_restart() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let path = f.git.root.path().join("local-token");
    tokio::fs::write(&path, TOKEN).await.unwrap();
    let local = Local::start(&f, instances(&f), Some(path.clone())).await;
    local.ready().await;
    tokio::fs::write(&path, "replacement-token").await.unwrap();
    let credential = local
        .runtime
        .service
        .github
        .credential(RepoContext::ById(1))
        .await
        .unwrap();
    assert_eq!(credential.expose(), TOKEN);
    let (status, comparison) = local.get(COMPARE).await;
    assert_eq!(status, StatusCode::OK, "{comparison}");
    tokio::fs::remove_file(&path).await.unwrap();
    assert_eq!(
        local
            .runtime
            .service
            .github
            .credential(RepoContext::ById(1))
            .await
            .unwrap()
            .expose(),
        TOKEN
    );
}

#[tokio::test]
async fn mutations_require_local_host_origin_and_csrf() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let local = Local::start(&f, instances(&f), token_file(&f)).await;
    local.ready().await;
    let comparison = local.comment("first").await;
    let path = review_path(&comparison, "/comments");
    let request = json!({
        "generation": comparison["review"]["review"]["generation"],
        "body": "second",
        "locator": {"snapshot": comparison["snapshot"], "file": comparison["files"][0]},
        "lines": null,
    });

    let mut foreign_host = local.write_headers();
    foreign_host.insert(header::HOST, "evil.example:80".parse().unwrap());
    let mut other_port = local.write_headers();
    other_port.insert(header::HOST, "127.0.0.1:1".parse().unwrap());
    let mut foreign_origin = local.write_headers();
    foreign_origin.insert(header::ORIGIN, "http://evil.example".parse().unwrap());
    let mut no_csrf = local.write_headers();
    no_csrf.remove("x-csrf-token");
    let mut wrong_csrf = local.write_headers();
    wrong_csrf.insert("x-csrf-token", "0".repeat(64).parse().unwrap());
    let mut no_origin = local.write_headers();
    no_origin.remove(header::ORIGIN);
    for (headers, code) in [
        (&foreign_host, "host_rejected"),
        (&other_port, "host_rejected"),
        (&foreign_origin, "csrf_rejected"),
        (&no_csrf, "csrf_rejected"),
        (&wrong_csrf, "csrf_rejected"),
        (&no_origin, "csrf_rejected"),
    ] {
        let (status, error) = local
            .send(Method::POST, &path, headers, request.clone())
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{error}");
        assert_eq!(error["error"], code);
    }
    let response = call(&local.app, Method::GET, COMPARE, &foreign_host, None).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    let (status, review) = local
        .send(Method::POST, &path, &local.write_headers(), request)
        .await;
    assert_eq!(status, StatusCode::OK, "{review}");
    assert_eq!(review["review"]["comments"].as_array().unwrap().len(), 2);
    assert_eq!(
        review["review"]["comments"][1]["author"]["github_user_id"],
        SERVICE_USER_ID
    );
}

#[tokio::test]
async fn api_reads_from_other_sites_are_rejected_before_opening_a_review() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let local = Local::start(&f, instances(&f), token_file(&f)).await;
    local.ready().await;
    let with_site = |site: &str| {
        let mut headers = local.read_headers();
        headers.insert("sec-fetch-site", site.parse().unwrap());
        headers
    };
    // `same-site` includes pages on other loopback ports.
    for site in ["cross-site", "same-site"] {
        let response = call(&local.app, Method::GET, COMPARE, &with_site(site), None).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{site}");
        assert_eq!(body(response).await["error"], "cross_site_rejected");
    }
    // A link from elsewhere may still open the page itself.
    let response = call(&local.app, Method::GET, "/", &with_site("cross-site"), None).await;
    assert_ne!(response.status(), StatusCode::FORBIDDEN);
    for site in ["same-origin", "none"] {
        let response = call(&local.app, Method::GET, COMPARE, &with_site(site), None).await;
        assert_eq!(response.status(), StatusCode::OK, "{site}");
    }
}

#[tokio::test]
async fn oauth_and_machine_routes_are_not_mounted() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let local = Local::start(&f, instances(&f), token_file(&f)).await;
    local.ready().await;
    for (method, path) in [
        (Method::GET, "/auth/login"),
        (Method::GET, "/auth/callback?code=x&state=y"),
        (Method::POST, "/auth/logout"),
        (Method::POST, "/api/machine/url"),
        (Method::GET, "/api/machine/reviews/42/abc"),
        (
            Method::POST,
            "/api/machine/reviews/42/abc/comments/c/replies",
        ),
    ] {
        let response = call(
            &local.app,
            method.clone(),
            path,
            &local.write_headers(),
            Some(json!({})),
        )
        .await;
        // The fallback only serves existing asset files, so unmounted GET routes are 404.
        // Other methods on unmounted paths get 404 or 405 from the GET-only fallback.
        let status = response.status();
        if method == Method::GET {
            assert_eq!(status, StatusCode::NOT_FOUND, "{method} {path}");
        } else {
            assert!(
                matches!(
                    status,
                    StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED
                ),
                "{method} {path}: {status}"
            );
        }
    }
}

#[tokio::test]
async fn instances_share_reviews_and_rebase_urls_to_the_current_port() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let parent = CacheLocation::instances_parent(&f.git.root.path().join("cache"));
    // Two instances start concurrently on one parent without cache lock errors.
    let (a, b) = tokio::join!(
        Local::start(&f, instances(&f), token_file(&f)),
        Local::start(&f, instances(&f), token_file(&f)),
    );
    a.ready().await;
    b.ready().await;
    let a_root = a.runtime.service.cache.config().cache_root.clone();
    let b_root = b.runtime.service.cache.config().cache_root.clone();
    assert_ne!(a_root, b_root);
    assert!(a_root.starts_with(std::fs::canonicalize(&parent).unwrap()));

    let comparison = a.comment("from a").await;
    let a_base = a.base();
    // Drop a's router and runtime so its cache lock is released for scavenging, but keep its
    // listener bound so `c` cannot be handed a's port and make the rebasing check ambiguous.
    let Local {
        runtime,
        app,
        _listener: a_listener,
    } = a;
    drop(app);
    drop(runtime);
    drop(b);
    assert!(a_root.is_dir());

    let c = Local::start(&f, instances(&f), token_file(&f)).await;
    c.ready().await;
    // Exited instances' directories are removed once their owner locks are free.
    assert!(!a_root.exists());
    assert!(!b_root.exists());
    let (status, review) = c.get(&review_path(&comparison, "")).await;
    assert_eq!(status, StatusCode::OK, "{review}");
    let doc = &review["review"];
    assert!(doc["url"].as_str().unwrap().starts_with(&c.base()), "{doc}");
    let anchor = doc["comments"][0]["anchor"]["url"].as_str().unwrap();
    assert!(anchor.starts_with(&c.base()), "{anchor}");
    assert!(!anchor.starts_with(&a_base));
    drop(a_listener);

    let (status, reopened) = c.get(COMPARE).await;
    assert_eq!(status, StatusCode::OK);
    assert!(reopened["review"]["review"]["url"]
        .as_str()
        .unwrap()
        .starts_with(&c.base()));
}

#[tokio::test]
async fn hosted_replica_rebases_urls_saved_by_a_local_instance() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let local = Local::start(&f, instances(&f), token_file(&f)).await;
    local.ready().await;
    let comparison = local.comment("from local").await;
    let local_base = local.base();
    drop(local);

    let store = ReviewStore::open(&f.js, 1, ReviewPolicy::default())
        .await
        .unwrap();
    let mut config = f.git.config("hosted");
    config.public_base = f.base.clone();
    let service = Service::new(config, f.github().await).await.unwrap();
    let auth = f.auth().await;
    let app = ReviewApi {
        service,
        auth,
        store,
    }
    .protected_router();
    let cookie = f.login(&app, 7).await;
    let path = format!("/review{}", review_path(&comparison, ""));
    let response = call(&app, Method::GET, &path, &headers(&cookie), None).await;
    let status = response.status();
    let review = body(response).await;
    assert_eq!(status, StatusCode::OK, "{review}");
    // The hosted base keeps its /review/ prefix; nothing points at the exited local port.
    let hosted = f.base.as_str();
    let doc = &review["review"];
    let url = doc["url"].as_str().unwrap();
    assert!(
        url.starts_with(&format!("{hosted}owner/repo/compare/")),
        "{url}"
    );
    let anchor = doc["comments"][0]["anchor"]["url"].as_str().unwrap();
    assert!(anchor.starts_with(hosted), "{anchor}");
    assert!(!doc.to_string().contains(&local_base), "{doc}");

    // Reopening through the hosted /api/compare rebases the stored review the same way.
    let compare = format!("/review{COMPARE}");
    let response = call(&app, Method::GET, &compare, &headers(&cookie), None).await;
    let status = response.status();
    let reopened = body(response).await;
    assert_eq!(status, StatusCode::OK, "{reopened}");
    let doc = &reopened["review"]["review"];
    let url = doc["url"].as_str().unwrap();
    assert!(
        url.starts_with(&format!("{hosted}owner/repo/compare/")),
        "{url}"
    );
    assert!(!doc.to_string().contains(&local_base), "{doc}");
}

#[cfg(unix)]
#[tokio::test]
async fn default_cache_works_in_a_group_writable_user_cache_dir() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    // Like ~/.cache under umask 002, with no private ancestor above it.
    let base = tempfile::Builder::new().tempdir_in("/tmp").unwrap();
    std::fs::set_permissions(base.path(), std::fs::Permissions::from_mode(0o775)).unwrap();
    let started = Local::try_start(&f, CacheLocation::Instances(base.path().to_owned())).await;
    let expected = group_is_user_private(base.path());
    let local = match started {
        Ok(local) => {
            assert_ne!(
                expected,
                Some(false),
                "base whose group is shared was accepted"
            );
            local
        }
        Err(error) => {
            // Group-write is only trusted when the group is the user's own.
            assert_ne!(
                expected,
                Some(true),
                "private-group base refused: {error:#}"
            );
            assert!(format!("{error:#}").contains("--cache-root"), "{error:#}");
            return;
        }
    };
    local.ready().await;
    let root = local.runtime.service.cache.config().cache_root.clone();
    let parent = CacheLocation::instances_parent(&std::fs::canonicalize(base.path()).unwrap());
    assert!(root.starts_with(&parent), "{}", root.display());
    let app = std::fs::metadata(base.path().join("harnx-review")).unwrap();
    assert_eq!(app.mode() & 0o777, 0o700);
}

/// Mirrors `privacy::user_private_group` for the group of `dir`, which may be inherited from a
/// setgid `/tmp` rather than the user's primary group. The group must be the user's primary
/// group, named after the user, with no other members. `None` when the members can't be listed
/// (no `getent`, as on macOS), in which case either outcome is accepted.
#[cfg(unix)]
fn group_is_user_private(dir: &std::path::Path) -> Option<bool> {
    use std::os::unix::fs::MetadataExt;
    let id = |flag: &str| {
        let output = std::process::Command::new("id").arg(flag).output().ok()?;
        Some(String::from_utf8(output.stdout).ok()?.trim().to_owned())
    };
    let (user, group, gid) = (id("-un")?, id("-gn")?, id("-g")?);
    let dir_gid = std::fs::metadata(dir).ok()?.gid().to_string();
    if user != group || gid != dir_gid {
        return Some(false);
    }
    let entry = std::process::Command::new("getent")
        .args(["group", &gid])
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    let entry = String::from_utf8(entry.stdout).ok()?;
    let members = entry.trim().rsplit(':').next().unwrap_or("");
    Some(
        members
            .split(',')
            .all(|member| member.is_empty() || member == user),
    )
}

#[cfg(unix)]
#[tokio::test]
async fn other_writable_user_cache_dir_is_refused_with_a_cache_root_hint() {
    use std::os::unix::fs::PermissionsExt;
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let base = tempfile::Builder::new().tempdir_in("/tmp").unwrap();
    std::fs::set_permissions(base.path(), std::fs::Permissions::from_mode(0o777)).unwrap();
    let error = Local::try_start(&f, CacheLocation::Instances(base.path().to_owned()))
        .await
        .err()
        .unwrap();
    assert!(format!("{error:#}").contains("--cache-root"), "{error:#}");
    assert!(!base.path().join("harnx-review").exists());
}

#[tokio::test]
async fn cache_root_option_uses_that_root_exclusively() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("review-cache");
    let local = Local::try_start(&f, CacheLocation::Root(root.clone()))
        .await
        .unwrap();
    local.ready().await;
    assert_eq!(
        local.runtime.service.cache.config().cache_root,
        std::fs::canonicalize(&root).unwrap(),
        "an explicit root is used as given, not as an instances parent"
    );
    assert!(root.join(".owner.lock").is_file());
    let (status, _) = local.get(COMPARE).await;
    assert_eq!(status, StatusCode::OK);
    // A second instance on the same root is refused instead of sharing it.
    let error = Local::try_start(&f, CacheLocation::Root(root.clone()))
        .await
        .err()
        .unwrap();
    assert!(format!("{error:#}").contains("already owned"), "{error:#}");
}

#[tokio::test]
async fn cache_root_option_refuses_a_generated_instance_directory() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let dir = tempfile::tempdir().unwrap();
    // An exited instance's directory, which the next instance start may scavenge. Reusing it
    // explicitly would lock it without the parent lock, so a scavenger could delete it live.
    let parent = CacheLocation::instances_parent(dir.path());
    let claim =
        harnx_review::cache::instances::InstanceClaim::claim(&parent, None, Duration::from_secs(5))
            .unwrap();
    let exited = claim.root().to_owned();
    drop(claim);
    let error = Local::try_start(&f, CacheLocation::Root(exited.clone()))
        .await
        .err()
        .unwrap();
    assert!(format!("{error:#}").contains("--cache-root"), "{error:#}");
    assert!(!exited.join(".owner.lock").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn cache_root_option_keeps_the_strict_ancestor_rule() {
    use std::os::unix::fs::PermissionsExt;
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    // Owned by the user and group-writable, which only the default cache location tolerates.
    let base = tempfile::Builder::new().tempdir_in("/tmp").unwrap();
    std::fs::set_permissions(base.path(), std::fs::Permissions::from_mode(0o775)).unwrap();
    let error = Local::try_start(&f, CacheLocation::Root(base.path().join("cache")))
        .await
        .err()
        .unwrap();
    assert!(
        format!("{error:#}").contains("group/other-writable"),
        "{error:#}"
    );
}
