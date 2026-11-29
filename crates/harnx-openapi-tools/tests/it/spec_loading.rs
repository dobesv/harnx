//! Startup spec-loading boundary: bounded local reads, policy-gated remote
//! fetches, and their limits. Mock servers are loopback-only, matching the
//! test sandbox's network namespace.

use std::{
    net::{IpAddr, Ipv4Addr},
    sync::{Arc, Mutex},
    time::Duration,
};

use futures_util::FutureExt;
use harnx_openapi_tools::{
    load::DEFAULT_MAX_SPEC_BYTES, load_document, LoadLimits, SpecDocument, SpecFetchPolicy,
    SpecKind, SpecSource,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader},
    net::TcpListener,
};

const SPEC: &str = r#"{"swagger": "2.0", "info": {"title": "t"}, "paths": {}}"#;
/// A value mock responses echo back so tests can prove diagnostics keep it
/// out of every error message.
const SENTINEL: &str = "SENTINEL-BODY-ECHO-4f1a";

struct MockSpec {
    port: u16,
    requests: Arc<Mutex<Vec<String>>>,
}

impl MockSpec {
    fn url(&self) -> String {
        format!("http://127.0.0.1:{}/spec.json", self.port)
    }

    fn https_url(&self) -> String {
        format!("https://127.0.0.1:{}/spec.json", self.port)
    }

    fn policy(&self) -> SpecFetchPolicy {
        SpecFetchPolicy::new().allow_destination("127.0.0.1", Some(self.port))
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }
}

async fn bind_mock() -> (TcpListener, MockSpec) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let requests = Arc::new(Mutex::new(Vec::new()));
    (listener, MockSpec { port, requests })
}

/// What the one-shot mock server answers with.
enum MockResponse {
    /// A complete response with Content-Length.
    Complete {
        status: &'static str,
        headers: &'static str,
        body: Vec<u8>,
    },
    /// A 200 response with no Content-Length, streamed to connection close.
    StreamToEof { body: Vec<u8> },
    /// Reads the request and never answers.
    NeverRespond,
    /// Sends 200 headers promising 4096 bytes, delivers a few, then stalls.
    MidBodyStall,
}

async fn serve(listener: TcpListener, requests: Arc<Mutex<Vec<String>>>, response: MockResponse) {
    let (stream, _) = listener.accept().await.unwrap();
    match response {
        MockResponse::Complete {
            status,
            headers,
            body,
        } => {
            let stream = read_request(stream, &requests).await;
            respond(stream, status, headers, &body).await;
        }
        MockResponse::StreamToEof { body } => {
            let stream = read_request(stream, &requests).await;
            respond_stream_to_eof(stream, &body).await;
        }
        MockResponse::NeverRespond => {
            let stream = read_request(stream, &requests).await;
            let _ = stream;
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
        MockResponse::MidBodyStall => {
            let mut stream = read_request(stream, &requests).await;
            let head =
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 4096\r\n\r\n";
            stream.write_all(head.as_bytes()).await.unwrap();
            stream.write_all(&[b'{'; 32]).await.unwrap();
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
    }
}

/// Fetch from a one-shot mock server whose canned response is expected to
/// fail; returns the sanitized error text.
async fn fetch_error_from_mock(
    response: MockResponse,
    policy_for_port: impl FnOnce(u16) -> SpecFetchPolicy,
    limits: LoadLimits,
) -> String {
    let (listener, mock) = bind_mock().await;
    let requests = mock.requests.clone();
    tokio::spawn(async move { serve(listener, requests, response).await });
    let source = SpecSource::remote(&mock.url()).unwrap();
    let policy = policy_for_port(mock.port);
    load_document(&source, &policy, &limits)
        .await
        .unwrap_err()
        .to_string()
}

fn loopback_policy(port: u16) -> SpecFetchPolicy {
    SpecFetchPolicy::new().allow_destination("127.0.0.1", Some(port))
}

/// Read one request head (GET, no body) and hand the stream back for the
/// response.
async fn read_request<S>(stream: S, requests: &Arc<Mutex<Vec<String>>>) -> S
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut reader = BufReader::new(stream);
    let mut head = String::new();
    loop {
        let before = head.len();
        assert_ne!(
            reader.read_line(&mut head).await.unwrap(),
            0,
            "spec client closed before sending a full request"
        );
        if &head[before..] == "\r\n" {
            break;
        }
    }
    requests.lock().unwrap().push(head);
    reader.into_inner()
}

async fn respond<S>(mut stream: S, status_line: &str, headers: &str, body: &[u8])
where
    S: AsyncWrite + Unpin,
{
    let head = format!(
        "HTTP/1.1 {status_line}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(body).await.unwrap();
}

/// A 200 response with no Content-Length: the client must stream until
/// EOF, which is what exercises the chunk-wise byte cap instead of the
/// declared-length check.
async fn respond_stream_to_eof<S>(mut stream: S, body: &[u8])
where
    S: AsyncWrite + Unpin,
{
    let head = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n";
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(body).await.unwrap();
}

#[tokio::test]
async fn remote_fetch_loads_spec_over_loopback_http_without_credentials() {
    harnx_core::require_nextest();
    let (listener, mock) = bind_mock().await;
    let requests = mock.requests.clone();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let stream = read_request(stream, &requests).await;
        respond(
            stream,
            "200 OK",
            "Content-Type: application/json\r\n",
            SPEC.as_bytes(),
        )
        .await;
    });
    let source = SpecSource::remote(&mock.url()).unwrap();
    let document = load_document(&source, &mock.policy(), &LoadLimits::default())
        .await
        .unwrap();
    server.await.unwrap();
    assert_eq!(document.kind, SpecKind::Swagger2);
    let requests = mock.requests();
    let request = &requests[0];
    assert!(
        request.starts_with("GET /spec.json HTTP/1.1\r\n"),
        "{request}"
    );
    let lowercase = request.to_ascii_lowercase();
    assert!(
        !lowercase.contains("authorization:"),
        "a spec fetch must not carry credentials: {request}"
    );
    assert!(
        !request.contains("Bearer "),
        "no tokens on a spec fetch: {request}"
    );
}

#[tokio::test]
async fn local_source_never_builds_a_fetch_client() {
    harnx_core::require_nextest();
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), SPEC).unwrap();
    // If the local branch consulted the fetch policy at all, this unusable
    // CA path would fail the load.
    let policy = SpecFetchPolicy::new().with_ca("/nonexistent/ca.pem");
    let document = load_document(
        &SpecSource::local(file.path()),
        &policy,
        &LoadLimits::default(),
    )
    .await
    .unwrap();
    assert_eq!(document.kind, SpecKind::Swagger2);
}

#[tokio::test]
async fn remote_fetch_refuses_loopback_without_permission_before_connecting() {
    harnx_core::require_nextest();
    let (listener, mock) = bind_mock().await;
    let source = SpecSource::remote(&mock.url()).unwrap();
    let error = load_document(&source, &SpecFetchPolicy::new(), &LoadLimits::default())
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("127.0.0.1"), "{error}");
    assert!(error.contains("spec destinations"), "{error}");
    assert!(listener.accept().now_or_never().is_none());
}

#[tokio::test]
async fn remote_fetch_refuses_redirect_without_following() {
    harnx_core::require_nextest();
    let (listener, mock) = bind_mock().await;
    let requests = mock.requests.clone();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let stream = read_request(stream, &requests).await;
        respond(
            stream,
            "301 Moved Permanently",
            &format!("Location: http://127.0.0.1:1/leak-{SENTINEL}\r\n"),
            b"",
        )
        .await;
        // Keep the listener open long enough to observe a follow-up
        // connection if the client tries to follow the redirect.
        if let Ok(Ok((second, _))) =
            tokio::time::timeout(Duration::from_millis(250), listener.accept()).await
        {
            let second = read_request(second, &requests).await;
            respond(second, "500 Internal Server Error", "", b"").await;
        }
    });
    let source = SpecSource::remote(&mock.url()).unwrap();
    let error = load_document(&source, &mock.policy(), &LoadLimits::default())
        .await
        .unwrap_err()
        .to_string();
    server.await.unwrap();
    assert!(error.contains("301"), "{error}");
    assert!(
        !error.contains(SENTINEL),
        "redirect target must not leak: {error}"
    );
    assert_eq!(mock.requests().len(), 1, "redirect must not be followed");
}

#[tokio::test]
async fn remote_fetch_enforces_byte_limit() {
    harnx_core::require_nextest();
    let body = format!(
        r#"{{"swagger": "2.0", "padding": "{SENTINEL}{}"}}"#,
        "x".repeat(128)
    )
    .into_bytes();
    let error = fetch_error_from_mock(
        MockResponse::Complete {
            status: "200 OK",
            headers: "Content-Type: application/json\r\n",
            body,
        },
        loopback_policy,
        LoadLimits {
            max_bytes: 32,
            fetch_timeout: Duration::from_secs(5),
        },
    )
    .await;
    assert!(error.contains("32-byte limit"), "{error}");
    assert!(
        !error.contains(SENTINEL),
        "oversized body must not leak: {error}"
    );
}

#[tokio::test]
async fn remote_fetch_enforces_streamed_byte_limit_without_content_length() {
    harnx_core::require_nextest();
    let body = format!(
        r#"{{"swagger": "2.0", "padding": "{SENTINEL}{}"}}"#,
        "x".repeat(256)
    )
    .into_bytes();
    let error = fetch_error_from_mock(
        MockResponse::StreamToEof { body },
        loopback_policy,
        LoadLimits {
            max_bytes: 32,
            fetch_timeout: Duration::from_secs(5),
        },
    )
    .await;
    assert!(error.contains("32-byte limit"), "{error}");
    assert!(
        !error.contains(SENTINEL),
        "streamed body must not leak: {error}"
    );
}

#[tokio::test]
async fn remote_fetch_enforces_time_limit() {
    harnx_core::require_nextest();
    let error = fetch_error_from_mock(
        MockResponse::NeverRespond,
        loopback_policy,
        LoadLimits {
            max_bytes: DEFAULT_MAX_SPEC_BYTES,
            fetch_timeout: Duration::from_millis(150),
        },
    )
    .await;
    assert!(error.contains("timed out"), "{error}");
}

#[tokio::test]
async fn remote_fetch_enforces_time_limit_mid_body() {
    harnx_core::require_nextest();
    // Headers promise more than is delivered, then the body stalls: the
    // fetch deadline must cover chunk streaming, not just the headers.
    let error = fetch_error_from_mock(
        MockResponse::MidBodyStall,
        loopback_policy,
        LoadLimits {
            max_bytes: DEFAULT_MAX_SPEC_BYTES,
            fetch_timeout: Duration::from_millis(150),
        },
    )
    .await;
    assert!(error.contains("timed out"), "{error}");
}

#[tokio::test]
async fn remote_fetch_reports_status_without_body_echo() {
    harnx_core::require_nextest();
    let body = format!(r#"{{"error": "{SENTINEL}"}}"#).into_bytes();
    let error = fetch_error_from_mock(
        MockResponse::Complete {
            status: "404 Not Found",
            headers: "Content-Type: application/json\r\n",
            body,
        },
        loopback_policy,
        LoadLimits::default(),
    )
    .await;
    assert!(error.contains("404"), "{error}");
    assert!(
        !error.contains(SENTINEL),
        "error body must not leak: {error}"
    );
    assert!(!error.contains("/spec.json"), "path must not leak: {error}");
}

#[tokio::test]
async fn remote_fetch_of_yaml_matches_local_parse() {
    harnx_core::require_nextest();
    let yaml = std::fs::read(crate::common::fixture_path("swagger2.yaml")).unwrap();
    let local = SpecDocument::from_path(&crate::common::fixture_path("swagger2.yaml")).unwrap();
    let (listener, mock) = bind_mock().await;
    let requests = mock.requests.clone();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let stream = read_request(stream, &requests).await;
        respond(
            stream,
            "200 OK",
            "Content-Type: application/yaml\r\n",
            &yaml,
        )
        .await;
    });
    let source = SpecSource::remote(&mock.url()).unwrap();
    let fetched = load_document(&source, &mock.policy(), &LoadLimits::default())
        .await
        .unwrap();
    assert_eq!(fetched.kind, local.kind);
    assert_eq!(fetched.version, local.version);
    assert_eq!(fetched.root, local.root);
}

async fn serve_tls_spec(
    listener: TcpListener,
    acceptor: Arc<tokio_rustls::TlsAcceptor>,
    requests: Arc<Mutex<Vec<String>>>,
) {
    let (stream, _) = listener.accept().await.unwrap();
    let Ok(stream) = acceptor.accept(stream).await else {
        return;
    };
    let stream = read_request(stream, &requests).await;
    respond(
        stream,
        "200 OK",
        "Content-Type: application/json\r\n",
        SPEC.as_bytes(),
    )
    .await;
}

async fn fetch_tls_document(mock: &MockSpec, policy: SpecFetchPolicy) -> SpecDocument {
    let source = SpecSource::remote(&mock.https_url()).unwrap();
    load_document(&source, &policy, &LoadLimits::default())
        .await
        .unwrap()
}

#[tokio::test]
async fn remote_fetch_over_https_with_configured_ca() {
    harnx_core::require_nextest();
    let tls = test_tls();
    let (listener, mock) = bind_mock().await;
    let requests = mock.requests.clone();
    let acceptor = tls_acceptor(&tls);
    let server = tokio::spawn(async move { serve_tls_spec(listener, acceptor, requests).await });
    let policy = tls_policy(&tls).allow_destination("127.0.0.1", Some(mock.port));
    let document = fetch_tls_document(&mock, policy).await;
    server.await.unwrap();
    assert_eq!(document.kind, SpecKind::Swagger2);
    let request = &mock.requests()[0];
    assert!(
        request.starts_with("GET /spec.json HTTP/1.1\r\n"),
        "{request}"
    );
    assert!(
        !request.to_ascii_lowercase().contains("authorization:"),
        "no credentials on a spec fetch: {request}"
    );
}

#[tokio::test]
async fn remote_fetch_over_https_fails_closed_without_ca() {
    harnx_core::require_nextest();
    let tls = test_tls();
    let (listener, mock) = bind_mock().await;
    let acceptor = tls_acceptor(&tls);
    tokio::spawn(async move {
        if let Ok((stream, _)) = listener.accept().await {
            let _ = acceptor.accept(stream).await;
        }
    });
    let source = SpecSource::remote(&mock.https_url()).unwrap();
    let policy = loopback_policy(mock.port);
    let error = load_document(&source, &policy, &LoadLimits::default())
        .await
        .unwrap_err()
        .to_string();
    assert!(!error.contains("/spec.json"), "path must not leak: {error}");
    assert!(!error.contains(SENTINEL), "{error}");
}

#[tokio::test]
async fn remote_fetch_offers_no_tls_client_identity() {
    harnx_core::require_nextest();
    let tls = test_tls();
    let (listener, mock) = bind_mock().await;
    let requests = mock.requests.clone();
    let acceptor = tls_acceptor_requesting_client_certs(&tls);
    let body = SPEC.as_bytes().to_vec();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let Ok(stream) = acceptor.accept(stream).await else {
            panic!("spec fetch TLS handshake failed");
        };
        assert!(
            stream.get_ref().1.peer_certificates().is_none(),
            "the spec fetch client must not offer a TLS client certificate"
        );
        let stream = read_request(stream, &requests).await;
        respond(
            stream,
            "200 OK",
            "Content-Type: application/json\r\n",
            &body,
        )
        .await;
    });
    let policy = tls_policy(&tls).allow_destination("127.0.0.1", Some(mock.port));
    let document = fetch_tls_document(&mock, policy).await;
    server.await.unwrap();
    assert_eq!(document.kind, SpecKind::Swagger2);
}

/// TLS material for the mock HTTPS servers: a self-signed CA plus a server
/// certificate for the literal 127.0.0.1, the way an operator would pin a
/// private spec server's CA. Kept as raw DER plus a CA PEM file; free
/// functions rebuild acceptors with different handshake policies.
struct TlsMaterial {
    ca_der: Vec<u8>,
    server_cert_der: Vec<u8>,
    server_key_der: Vec<u8>,
    ca: std::path::PathBuf,
    _dir: tempfile::TempDir,
}

fn tls_acceptor(tls: &TlsMaterial) -> Arc<tokio_rustls::TlsAcceptor> {
    use tokio_rustls::rustls::{
        pki_types::{CertificateDer, PrivateKeyDer},
        ServerConfig,
    };
    let config = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(tls.server_cert_der.clone())],
            PrivateKeyDer::try_from(tls.server_key_der.clone()).unwrap(),
        )
        .unwrap();
    Arc::new(tokio_rustls::TlsAcceptor::from(Arc::new(config)))
}

/// An acceptor that requests a client certificate but accepts anonymous
/// clients: a fetch client that wrongly carried an API client identity
/// would offer a cert here and fail verification (its issuer is not this
/// fixture's CA), while a credential-free client offers nothing.
fn tls_acceptor_requesting_client_certs(tls: &TlsMaterial) -> Arc<tokio_rustls::TlsAcceptor> {
    use tokio_rustls::rustls::{
        pki_types::{CertificateDer, PrivateKeyDer},
        server::WebPkiClientVerifier,
        RootCertStore, ServerConfig,
    };
    // rustls refuses a verifier with no root anchors; pin the fixture CA so
    // the handshake requests a certificate without trusting any identity
    // the fetch client could offer.
    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from(tls.ca_der.clone())).unwrap();
    let verifier = WebPkiClientVerifier::builder(Arc::new(roots))
        .allow_unauthenticated()
        .build()
        .unwrap();
    let config = ServerConfig::builder()
        .with_client_cert_verifier(verifier)
        .with_single_cert(
            vec![CertificateDer::from(tls.server_cert_der.clone())],
            PrivateKeyDer::try_from(tls.server_key_der.clone()).unwrap(),
        )
        .unwrap();
    Arc::new(tokio_rustls::TlsAcceptor::from(Arc::new(config)))
}

fn tls_policy(tls: &TlsMaterial) -> SpecFetchPolicy {
    SpecFetchPolicy::new().with_ca(&tls.ca)
}

fn test_tls() -> TlsMaterial {
    use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, KeyPair, SanType};

    // The workspace rustls graph enables the aws-lc-rs provider, so the
    // test process must pick it explicitly.
    tokio_rustls::rustls::crypto::aws_lc_rs::default_provider()
        .install_default()
        .expect("install rustls aws-lc-rs provider");

    let ca_key = KeyPair::generate().unwrap();
    let mut ca_params = CertificateParams::new(vec![]).unwrap();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params
        .distinguished_name
        .push(DnType::CommonName, "spec fetch test CA");
    let ca_cert = ca_params.self_signed(&ca_key).unwrap();
    let ca_der = ca_cert.der().to_vec();
    let issuer = rcgen::Issuer::new(ca_params, ca_key);

    let server_key = KeyPair::generate().unwrap();
    let mut server_params = CertificateParams::new(vec![]).unwrap();
    server_params.subject_alt_names =
        vec![SanType::IpAddress(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)))];
    let server_cert = server_params.signed_by(&server_key, &issuer).unwrap();

    let dir = tempfile::TempDir::new().unwrap();
    let ca = dir.path().join("ca.pem");
    std::fs::write(&ca, ca_cert.pem()).unwrap();
    TlsMaterial {
        ca_der,
        server_cert_der: server_cert.der().to_vec(),
        server_key_der: server_key.serialize_der(),
        ca,
        _dir: dir,
    }
}
