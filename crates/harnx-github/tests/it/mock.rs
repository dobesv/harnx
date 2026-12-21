// SPDX-License-Identifier: MIT OR Apache-2.0

//! A loopback GitHub stand-in: every request is recorded and answered by the test's
//! handler, so each test states exactly what GitHub says.

use axum::{
    body::Body,
    extract::{Request, State},
    http::{HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
    Router,
};
use harnx_github::{
    ApiBase, Backend, Bucket, ClientOptions, Github, Paused, RequestPolicy, ResponseRate, Secret,
};
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug)]
pub struct Hit {
    pub method: Method,
    pub path: String,
    pub headers: HeaderMap,
}

type Handler = Box<dyn Fn(&Hit) -> Response + Send + Sync>;

struct MockState {
    hits: Mutex<Vec<Hit>>,
    handler: Handler,
    origin: String,
    key: std::path::PathBuf,
}

async fn record(State(state): State<Arc<MockState>>, request: Request) -> Response {
    let hit = Hit {
        method: request.method().clone(),
        path: request.uri().path().to_owned(),
        headers: request.headers().clone(),
    };
    state.hits.lock().unwrap().push(hit.clone());
    (state.handler)(&hit)
}

pub struct Mock {
    state: Arc<MockState>,
    _root: tempfile::TempDir,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Mock {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Mock {
    pub async fn start(handler: impl Fn(&Hit) -> Response + Send + Sync + 'static) -> Self {
        let root = tempfile::tempdir().unwrap();
        let key = root.path().join("app-key.pem");
        tokio::fs::write(&key, include_bytes!("data/app-test-key.pem"))
            .await
            .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let state = Arc::new(MockState {
            hits: Mutex::default(),
            handler: Box::new(handler),
            origin: format!("http://{}", listener.local_addr().unwrap()),
            key,
        });
        let router = Router::new().fallback(record).with_state(state.clone());
        let server = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        Self {
            state,
            _root: root,
            server,
        }
    }

    pub fn hits(&self) -> Vec<Hit> {
        self.state.hits.lock().unwrap().clone()
    }

    pub fn paths(&self) -> Vec<String> {
        self.hits().into_iter().map(|hit| hit.path).collect()
    }

    pub fn count(&self, path: &str) -> usize {
        self.hits().iter().filter(|hit| hit.path == path).count()
    }

    /// Client options pointing at the mock under `prefix`.
    pub fn options(&self, prefix: &str) -> ClientOptions {
        ClientOptions {
            api: ApiBase::from_url_str(&format!("{}{prefix}", self.state.origin)).unwrap(),
            ..ClientOptions::default()
        }
    }

    /// An App-backed client that looks installations up per repository.
    pub fn app(&self, options: ClientOptions) -> Github {
        let backend = Backend::App {
            app_id: "1".into(),
            installation_id: None,
            private_key_file: self.state.key.clone(),
        };
        Github::new(backend, options).unwrap()
    }
}

/// A PAT-backed client.
pub fn pat(options: ClientOptions) -> Github {
    let token = Secret::new("ghp_test".into()).unwrap();
    Github::new(Backend::Pat(Some(token)), options).unwrap()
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

pub fn json(status: StatusCode, value: serde_json::Value) -> Response {
    reply(
        status,
        &[("content-type", "application/json")],
        value.to_string(),
    )
}

/// An installation access token for `installation`, valid for `seconds`.
pub fn minted(installation: u64, serial: usize, seconds: i64) -> Response {
    let expires = chrono::Utc::now() + chrono::Duration::seconds(seconds);
    json(
        StatusCode::CREATED,
        serde_json::json!({
            "token": format!("ghs_{installation}_{serial}"),
            "expires_at": expires.to_rfc3339(),
        }),
    )
}

/// Records every response and pauses the buckets it is told to.
#[derive(Default)]
pub struct Recorder {
    pub seen: Mutex<Vec<(Bucket, ResponseRate)>>,
    pub paused: Mutex<Vec<Bucket>>,
    pub asked: Mutex<Vec<Bucket>>,
}

impl RequestPolicy for Recorder {
    fn before_send(&self, bucket: &Bucket) -> Result<(), Paused> {
        self.asked.lock().unwrap().push(*bucket);
        if self.paused.lock().unwrap().contains(bucket) {
            return Err(Paused {
                resume_at: chrono::Utc::now() + chrono::Duration::seconds(30),
            });
        }
        Ok(())
    }

    fn after_response(&self, bucket: &Bucket, response: &ResponseRate) {
        self.seen.lock().unwrap().push((*bucket, response.clone()));
    }
}

impl Recorder {
    pub fn seen(&self) -> Vec<(Bucket, ResponseRate)> {
        self.seen.lock().unwrap().clone()
    }
}
