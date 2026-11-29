//! Local HTTP/HTTPS/mTLS recorder for dispatcher integration tests.

use std::{
    collections::VecDeque,
    net::{IpAddr, Ipv4Addr},
    path::PathBuf,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use futures_util::FutureExt;
use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair, SanType};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    net::TcpListener,
};
use tokio_rustls::{
    rustls::{
        pki_types::{CertificateDer, PrivateKeyDer},
        server::WebPkiClientVerifier,
        RootCertStore, ServerConfig,
    },
    TlsAcceptor,
};

#[derive(Clone, Debug)]
pub struct RecordedRequest {
    pub method: String,
    pub target: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl RecordedRequest {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

#[derive(Clone)]
pub enum PlannedResponse {
    Http {
        status: String,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    },
    DropAfterRead,
    WaitForRelease(Arc<tokio::sync::Notify>),
}

impl PlannedResponse {
    pub fn json(status: &str, headers: Vec<(&str, &str)>, body: impl Into<Vec<u8>>) -> Self {
        Self::with_body(status, "application/json", headers, body.into())
    }

    pub fn text(status: &str, headers: Vec<(&str, &str)>, body: impl Into<Vec<u8>>) -> Self {
        Self::with_body(status, "text/plain", headers, body.into())
    }

    fn with_body(status: &str, media: &str, headers: Vec<(&str, &str)>, body: Vec<u8>) -> Self {
        let headers = std::iter::once(("Content-Type", media))
            .chain(headers)
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        Self::Http {
            status: status.to_string(),
            headers,
            body,
        }
    }

    pub fn empty(status: &str, headers: Vec<(&str, &str)>) -> Self {
        Self::Http {
            status: status.to_string(),
            headers: headers
                .into_iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            body: Vec::new(),
        }
    }
    pub fn chunked(status: &str, content_type: &str, chunks: Vec<Vec<u8>>) -> Self {
        let mut body = Vec::new();
        for chunk in chunks {
            body.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
            body.extend(chunk);
            body.extend_from_slice(b"\r\n");
        }
        body.extend_from_slice(b"0\r\n\r\n");
        Self::Http {
            status: status.to_string(),
            headers: vec![
                ("Content-Type".into(), content_type.into()),
                ("Transfer-Encoding".into(), "chunked".into()),
            ],
            body,
        }
    }
}

pub type DefaultResponder = Arc<dyn Fn(&RecordedRequest) -> PlannedResponse + Send + Sync>;

pub struct MockRecorder {
    pub port: u16,
    scheme: &'static str,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    accepts: Arc<AtomicUsize>,
    peer_certs: Arc<Mutex<Vec<bool>>>,
    queue: Arc<Mutex<VecDeque<PlannedResponse>>>,
    task: tokio::task::JoinHandle<()>,
}

impl MockRecorder {
    pub async fn spawn_http(default_responder: DefaultResponder) -> Self {
        Self::spawn("http", None, default_responder).await
    }

    pub async fn spawn_https(
        acceptor: Arc<TlsAcceptor>,
        default_responder: DefaultResponder,
    ) -> Self {
        Self::spawn("https", Some(acceptor), default_responder).await
    }

    async fn spawn(
        scheme: &'static str,
        acceptor: Option<Arc<TlsAcceptor>>,
        default_responder: DefaultResponder,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let accepts = Arc::new(AtomicUsize::new(0));
        let peer_certs = Arc::new(Mutex::new(Vec::new()));
        let queue = Arc::new(Mutex::new(VecDeque::new()));

        let state = ServerState {
            requests: Arc::clone(&requests),
            accepts: Arc::clone(&accepts),
            peer_certs: Arc::clone(&peer_certs),
            queue: Arc::clone(&queue),
            default_responder,
        };
        let task = tokio::spawn(accept_loop(listener, acceptor, state));
        Self {
            port,
            scheme,
            requests,
            accepts,
            peer_certs,
            queue,
            task,
        }
    }

    pub fn url(&self, path: &str) -> String {
        format!("{}://127.0.0.1:{}{path}", self.scheme, self.port)
    }

    pub fn enqueue(&self, response: PlannedResponse) {
        self.queue.lock().unwrap().push_back(response);
    }

    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.requests.lock().unwrap().clone()
    }

    pub fn request_count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    pub fn accept_count(&self) -> usize {
        self.accepts.load(Ordering::SeqCst)
    }

    pub fn peer_certs_seen(&self) -> Vec<bool> {
        self.peer_certs.lock().unwrap().clone()
    }
}

impl Drop for MockRecorder {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[derive(Clone)]
struct ServerState {
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    accepts: Arc<AtomicUsize>,
    peer_certs: Arc<Mutex<Vec<bool>>>,
    queue: Arc<Mutex<VecDeque<PlannedResponse>>>,
    default_responder: DefaultResponder,
}

async fn accept_loop(
    listener: TcpListener,
    acceptor: Option<Arc<TlsAcceptor>>,
    state: ServerState,
) {
    while let Ok((stream, _)) = listener.accept().await {
        state.accepts.fetch_add(1, Ordering::SeqCst);
        let state = state.clone();
        let acceptor = acceptor.clone();
        tokio::spawn(async move {
            match acceptor {
                Some(acceptor) => {
                    let Ok(tls) = acceptor.accept(stream).await else {
                        return;
                    };
                    let has_cert = tls
                        .get_ref()
                        .1
                        .peer_certificates()
                        .is_some_and(|certs| !certs.is_empty());
                    state.peer_certs.lock().unwrap().push(has_cert);
                    handle_connection(tls, state).await;
                }
                None => handle_connection(stream, state).await,
            }
        });
    }
}

async fn handle_connection<S>(stream: S, state: ServerState)
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut reader = BufReader::new(stream);
    let Some(req) = read_http_request(&mut reader).await else {
        return;
    };
    let mut stream = reader.into_inner();
    let planned = state
        .queue
        .lock()
        .unwrap()
        .pop_front()
        .unwrap_or_else(|| (state.default_responder)(&req));
    state.requests.lock().unwrap().push(req.clone());

    match planned {
        PlannedResponse::DropAfterRead => {
            drop(stream);
        }
        PlannedResponse::WaitForRelease(release) => {
            release.notified().await;
            drop(stream);
        }
        PlannedResponse::Http {
            status,
            headers,
            body,
        } => {
            write_http_response(&mut stream, &req.method, &status, &headers, &body).await;
        }
    }
}

async fn read_http_request<S>(reader: &mut BufReader<S>) -> Option<RecordedRequest>
where
    S: AsyncRead + Unpin,
{
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).await.ok()? == 0 {
        return None;
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?.to_string();
    let target = parts.next()?.to_string();

    let headers = read_headers(reader).await?;
    let content_length = headers
        .iter()
        .find(|(name, _)| name == "content-length")
        .and_then(|(_, value)| value.parse::<usize>().ok())
        .unwrap_or(0);
    let chunked = headers
        .iter()
        .any(|(name, value)| name == "transfer-encoding" && value.eq_ignore_ascii_case("chunked"));

    let body = if chunked {
        read_chunked_body(reader).await?
    } else if content_length > 0 {
        let mut buf = vec![0u8; content_length];
        reader.read_exact(&mut buf).await.ok()?;
        buf
    } else {
        Vec::new()
    };

    Some(RecordedRequest {
        method,
        target,
        headers,
        body,
    })
}

async fn read_headers<S>(reader: &mut BufReader<S>) -> Option<Vec<(String, String)>>
where
    S: AsyncRead + Unpin,
{
    let mut headers = Vec::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).await.ok()? == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((name, value)) = line.trim_end_matches(['\r', '\n']).split_once(':') {
            let lower = name.trim().to_ascii_lowercase();
            let val = value.trim().to_string();
            headers.push((lower, val));
        }
    }

    Some(headers)
}

async fn read_chunked_body<S>(reader: &mut BufReader<S>) -> Option<Vec<u8>>
where
    S: AsyncRead + Unpin,
{
    let mut out = Vec::new();
    loop {
        let mut size_line = String::new();
        if reader.read_line(&mut size_line).await.ok()? == 0 {
            return None;
        }
        let hex = size_line.trim().split(';').next().unwrap_or("");
        let size = usize::from_str_radix(hex, 16).ok()?;
        if size == 0 {
            let mut trailer = String::new();
            let _ = reader.read_line(&mut trailer).await;
            break;
        }
        let mut chunk = vec![0u8; size];
        reader.read_exact(&mut chunk).await.ok()?;
        out.extend_from_slice(&chunk);
        let mut crlf = [0u8; 2];
        reader.read_exact(&mut crlf).await.ok()?;
    }
    Some(out)
}

async fn write_http_response<S>(
    stream: &mut S,
    request_method: &str,
    status: &str,
    headers: &[(String, String)],
    body: &[u8],
) where
    S: AsyncWrite + Unpin,
{
    let mut head = format!("HTTP/1.1 {status}\r\n");
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    if !headers.iter().any(|(name, _)| {
        name.eq_ignore_ascii_case("content-length")
            || name.eq_ignore_ascii_case("transfer-encoding")
    }) {
        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    head.push_str("Connection: close\r\n\r\n");
    let _ = stream.write_all(head.as_bytes()).await;
    if !request_method.eq_ignore_ascii_case("HEAD") && !body.is_empty() {
        let _ = stream.write_all(body).await;
    }
    let _ = stream.flush().await;
}

pub async fn assert_listener_untouched(listener: &TcpListener) {
    tokio::time::sleep(Duration::from_millis(25)).await;
    assert!(
        listener.accept().now_or_never().is_none(),
        "unexpected connection arrived at listener"
    );
}

pub struct TlsFixture {
    pub ca: PathBuf,
    pub cert: PathBuf,
    pub key: PathBuf,
    ca_der: Vec<u8>,
    server_cert_der: Vec<u8>,
    server_key_der: Vec<u8>,
    _dir: tempfile::TempDir,
}

impl TlsFixture {
    pub fn generate() -> Self {
        let _ = tokio_rustls::rustls::crypto::aws_lc_rs::default_provider().install_default();

        let ca_key = KeyPair::generate().unwrap();
        let mut ca_params = CertificateParams::new(vec![]).unwrap();
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        ca_params
            .distinguished_name
            .push(DnType::CommonName, "dispatch auth test CA");
        let ca_cert = ca_params.self_signed(&ca_key).unwrap();
        let ca_der = ca_cert.der().to_vec();
        let issuer = Issuer::new(ca_params, ca_key);

        let server_key = KeyPair::generate().unwrap();
        let mut server_params = CertificateParams::new(vec![]).unwrap();
        server_params
            .distinguished_name
            .push(DnType::CommonName, "127.0.0.1");
        server_params.subject_alt_names =
            vec![SanType::IpAddress(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)))];
        let server_cert = server_params.signed_by(&server_key, &issuer).unwrap();

        let client_key = KeyPair::generate().unwrap();
        let mut client_params = CertificateParams::new(vec![]).unwrap();
        client_params
            .distinguished_name
            .push(DnType::CommonName, "dispatch auth test client");
        let client_cert = client_params.signed_by(&client_key, &issuer).unwrap();

        let dir = tempfile::TempDir::new().unwrap();
        let ca = dir.path().join("ca.pem");
        let cert = dir.path().join("client-cert.pem");
        let key = dir.path().join("client-key.pem");
        std::fs::write(&ca, ca_cert.pem()).unwrap();
        std::fs::write(&cert, client_cert.pem()).unwrap();
        std::fs::write(&key, client_key.serialize_pem()).unwrap();

        Self {
            ca,
            cert,
            key,
            ca_der,
            server_cert_der: server_cert.der().to_vec(),
            server_key_der: server_key.serialize_der(),
            _dir: dir,
        }
    }

    pub fn acceptor(&self, require_client_cert: bool) -> Arc<TlsAcceptor> {
        let cert = CertificateDer::from(self.server_cert_der.clone());
        let key = PrivateKeyDer::try_from(self.server_key_der.clone()).unwrap();
        let config = if require_client_cert {
            let mut roots = RootCertStore::empty();
            roots
                .add(CertificateDer::from(self.ca_der.clone()))
                .unwrap();
            let verifier = WebPkiClientVerifier::builder(Arc::new(roots))
                .build()
                .unwrap();
            ServerConfig::builder()
                .with_client_cert_verifier(verifier)
                .with_single_cert(vec![cert], key)
                .unwrap()
        } else {
            ServerConfig::builder()
                .with_no_client_auth()
                .with_single_cert(vec![cert], key)
                .unwrap()
        };
        Arc::new(TlsAcceptor::from(Arc::new(config)))
    }
}
