//! The plain upstream clients of shared mode and `--mcp-stdio` refuse every
//! redirect: the bearer token, `--header` values and the request body never
//! reach a redirect target, even on the same origin.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::http::{header, HeaderMap, StatusCode};
use axum::routing::post;
use axum::Router;
use clap::Parser;

use crate::cli::Cli;
use crate::client_handler::RemoteClientHandler;
use crate::native::upstream_connector::connect_over;

const API_KEY: &str = "redirect-api-key-4f1d";
const BEARER: &str = "redirect-bearer-9c2e";

/// Records every request that reaches a redirect target.
#[derive(Default)]
struct Target {
    hits: AtomicUsize,
    credentials: Mutex<Vec<String>>,
}

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let base = format!("http://{}", listener.local_addr().expect("local addr"));
    tokio::spawn(async move { axum::serve(listener, app).await.expect("serve") });
    base
}

fn recording(target: Arc<Target>) -> axum::routing::MethodRouter {
    post(move |headers: HeaderMap, _body: String| {
        let target = target.clone();
        async move {
            target.hits.fetch_add(1, Ordering::SeqCst);
            for name in ["x-api-key", "authorization"] {
                if let Some(value) = headers.get(name) {
                    let value = value.to_str().unwrap_or_default().to_owned();
                    target.credentials.lock().expect("lock").push(value);
                }
            }
            "followed"
        }
    })
}

/// `/cross` 307s to another origin; `/same` 307s to `/final` on this one.
/// Both targets record what reaches them.
async fn redirecting_upstream(target: Arc<Target>) -> String {
    let other = serve(Router::new().fallback(recording(target.clone()))).await;
    let cross = format!("{other}/mcp");
    let app = Router::new()
        .route(
            "/cross",
            post(move || {
                let cross = cross.clone();
                async move { (StatusCode::TEMPORARY_REDIRECT, [(header::LOCATION, cross)]) }
            }),
        )
        .route(
            "/same",
            post(|| async {
                (
                    StatusCode::TEMPORARY_REDIRECT,
                    [(header::LOCATION, "/final")],
                )
            }),
        )
        .route("/final", recording(target));
    serve(app).await
}

#[tokio::test]
async fn shared_mode_refuses_every_redirect() {
    harnx_core::require_nextest();
    let target = Arc::new(Target::default());
    let base = redirecting_upstream(target.clone()).await;
    let header = format!("x-api-key: {API_KEY}");
    let url = format!("{base}/mcp");
    let cli = Cli::parse_from([
        "harnx-mcp-remote",
        "--url",
        &url,
        "--bearer-token",
        BEARER,
        "--header",
        &header,
    ]);
    let parts = crate::transport::build_shared_upstream(&cli)
        .await
        .expect("shared parts");
    for path in ["/cross", "/same"] {
        let response = parts
            .http
            .http
            .post(format!("{base}{path}"))
            .header("x-api-key", API_KEY)
            .bearer_auth(BEARER)
            .body("tools/call body")
            .send()
            .await
            .expect("request completes");
        assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT, "{path}");
    }
    assert_eq!(target.hits.load(Ordering::SeqCst), 0);
    assert!(target.credentials.lock().expect("lock").is_empty());
}

/// Drives the real `--mcp-stdio` transport: its first MCP request is
/// redirected, so the connect fails and the target sees nothing.
#[tokio::test]
async fn stdio_mode_refuses_every_redirect() {
    harnx_core::require_nextest();
    let target = Arc::new(Target::default());
    let base = redirecting_upstream(target.clone()).await;
    let header = format!("x-api-key: {API_KEY}");
    for path in ["/cross", "/same"] {
        let url = format!("{base}{path}");
        let cli = Cli::parse_from([
            "harnx-mcp-remote",
            "--mcp-stdio",
            "--url",
            &url,
            "--bearer-token",
            BEARER,
            "--header",
            &header,
        ]);
        let transport = crate::transport::build_transport(&cli)
            .await
            .expect("stdio transport");
        let connected = connect_over(RemoteClientHandler, transport).await;
        assert!(connected.is_err(), "{path}: a redirect is not an MCP reply");
        assert_eq!(
            *target.credentials.lock().expect("lock"),
            Vec::<String>::new(),
            "{path}"
        );
        assert_eq!(target.hits.load(Ordering::SeqCst), 0, "{path}");
    }
}
