//! OAuth 2.0 client credentials (RFC 6749 §4.4), with a lazy in-memory cache.

use std::{borrow::Cow, fmt, path::Path, sync::Arc};

use anyhow::{anyhow, Result};
use reqwest::header::HeaderValue;
use url::{form_urlencoded, Url};

use crate::redact::{redact_secret_variants, redact_secrets};

mod cache;
mod exchange;
mod token;

use cache::{Core, Rejection, Why};
use exchange::Grant;

/// Credential snapshot for one request. Keep it until the response arrives:
/// two exchanges can return identical bearer bytes but install distinct
/// generations. The snapshot must never be serialized or logged as text.
#[derive(Clone)]
pub struct AccessToken(Arc<HeaderValue>);

impl AccessToken {
    /// Return a sensitive `Authorization` header value (`Bearer …`).
    pub fn authorization_header(&self) -> HeaderValue {
        self.0.as_ref().clone()
    }
}

impl fmt::Debug for AccessToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AccessToken([redacted])")
    }
}

/// One service account's token exchange and shared cache. Clones share the
/// same credential generations and in-flight exchange.
#[derive(Clone)]
pub struct ClientCredentialsProvider {
    core: Arc<Core>,
}

impl ClientCredentialsProvider {
    /// Read the file-only client secret (stripping only trailing CR/LF). The
    /// first token exchange is lazy. Call this on a blocking thread.
    ///
    /// The caller must validate `endpoint` and supply a dedicated client with
    /// redirects and ambient proxies disabled, no API credentials, and the
    /// caller's intended TLS and destination policy. This constructor does no
    /// network I/O and does not validate that policy.
    pub fn new(
        endpoint: Url,
        client_id: String,
        client_secret_file: &Path,
        scopes: Vec<String>,
        http: reqwest::Client,
    ) -> Result<Self> {
        let grant = Grant::new(endpoint, client_id, client_secret_file, scopes, http)?;
        Ok(Self {
            core: Arc::new(Core::new(grant)),
        })
    }

    /// Obtain a token for a new request, refreshing lazily within 60 seconds
    /// of expiry. If a concurrent rejection empties the cache between the
    /// freshness check and the snapshot, try once more before failing closed.
    pub async fn token(&self) -> Result<AccessToken> {
        self.ensure_fresh().await?;
        #[cfg(test)]
        self.core.before_token_snapshot().await;
        if let Some(token) = self.core.current_token() {
            return Ok(token);
        }
        self.ensure_fresh().await?;
        #[cfg(test)]
        self.core.before_token_snapshot().await;
        self.require_cached_token()
    }

    /// Retire only the exact generation that received a 401. No network I/O
    /// and no replay. Returns whether the current generation was retired.
    pub fn reject(&self, sent: &AccessToken) -> bool {
        self.core.reject(sent)
    }

    /// After a 401, obtain a token for a caller-approved replay, without
    /// replaying anything here. Retire only the sent generation. A replacement
    /// already installed by another caller is reusable until actual expiry.
    pub async fn renew_rejected(&self, sent: &AccessToken) -> Result<AccessToken> {
        Core::acquire_or_join(&self.core, Why::Rejected(Rejection::Generation(sent))).await?;
        self.require_cached_token()
    }

    fn require_cached_token(&self) -> Result<AccessToken> {
        self.core
            .current_token()
            .ok_or_else(|| anyhow!("client-credentials token is unavailable; retry the call"))
    }

    /// Scrub the client secret and current/recently retired tokens, including
    /// their bearer-header, form-encoded and percent-encoded variants.
    pub fn redact<'a>(&self, text: &'a str) -> Cow<'a, str> {
        let secrets = self.core.token_secrets();
        let mut refs = secrets.iter().map(String::as_str).collect::<Vec<_>>();
        refs.push(self.core.grant.client_secret());
        redact_secret_variants(text, &refs)
    }

    /// Snapshot the OAuth secret and retained tokens for a whole upstream
    /// response. Pass sent headers too: an in-flight response may outlive the
    /// cache's retired-token retention window.
    pub fn response_redactor<'a>(
        &self,
        additional: impl IntoIterator<Item = &'a str>,
    ) -> Result<crate::redact::SecretRedactor> {
        let mut secrets = self.core.token_secrets();
        secrets.push(self.core.grant.client_secret().to_owned());
        secrets.extend(additional.into_iter().map(str::to_owned));
        Ok(crate::redact::SecretRedactor::new(
            secrets.iter().map(String::as_str),
        )?)
    }

    /// Keep MCP's separate freshness-then-stamp boundary. New consumers should
    /// use [`Self::token`] instead.
    #[doc(hidden)]
    pub async fn ensure_fresh(&self) -> Result<()> {
        Core::acquire_or_join(&self.core, Why::Proactive).await
    }

    /// Snapshot the cached header without I/O or a second freshness check.
    /// For MCP's separate stamp step only.
    #[doc(hidden)]
    pub fn cached_header(&self) -> Option<HeaderValue> {
        self.core
            .current_token()
            .map(|token| token.authorization_header())
    }

    /// MCP compatibility: compare the header that rmcp sent by value, with
    /// `None` meaning mandatory refresh. New consumers should keep the
    /// generation-bearing snapshot and use [`Self::reject`] or
    /// [`Self::renew_rejected`].
    #[doc(hidden)]
    pub async fn refresh_after_header_rejection(&self, header: Option<&HeaderValue>) -> Result<()> {
        Core::acquire_or_join(&self.core, Why::Rejected(Rejection::Header(header))).await
    }

    /// Preserve the exact approved MCP redaction behavior. REST consumers use
    /// [`Self::redact`] for encoded variants of tokens as well.
    #[doc(hidden)]
    pub fn redact_mcp<'a>(&self, text: &'a str) -> Cow<'a, str> {
        let mut secrets = self.core.token_secrets();
        let secret = self.core.grant.client_secret();
        secrets.push(secret.to_owned());
        let encoded = form_urlencoded::byte_serialize(secret.as_bytes()).collect::<String>();
        if encoded != secret {
            secrets.push(encoded);
        }
        redact_secrets(text, &secrets)
    }
}

#[cfg(test)]
mod token_snapshot_recovery_tests {
    use std::time::Duration;

    use super::*;
    use tokio::{
        io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader},
        net::TcpListener,
        time::timeout,
    };

    const DEADLINE: Duration = Duration::from_secs(5);

    async fn provider() -> (ClientCredentialsProvider, TcpListener) {
        let endpoint = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/token", endpoint.local_addr().unwrap())
            .parse()
            .unwrap();
        let secret = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(secret.path(), "test-secret").unwrap();
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let provider = ClientCredentialsProvider::new(
            url,
            "test-client".into(),
            secret.path(),
            Vec::new(),
            http,
        )
        .unwrap();
        (provider, endpoint)
    }

    async fn read_token_request(socket: &mut tokio::net::TcpStream) {
        let mut reader = BufReader::new(socket);
        let mut content_length = None;
        loop {
            let mut line = Vec::new();
            let bytes = timeout(DEADLINE, reader.read_until(b'\n', &mut line))
                .await
                .expect("token request headers timed out")
                .unwrap();
            assert_ne!(bytes, 0, "token request ended before its headers");
            if line == b"\r\n" {
                break;
            }
            if let Some((name, value)) = std::str::from_utf8(&line).unwrap().split_once(':') {
                if name.eq_ignore_ascii_case("content-length") {
                    content_length = Some(value.trim().parse::<usize>().unwrap());
                }
            }
        }

        let body_length = content_length.expect("token request omitted Content-Length");
        let mut request_body = vec![0; body_length];
        timeout(DEADLINE, reader.read_exact(&mut request_body))
            .await
            .expect("token request body timed out")
            .unwrap();
    }

    async fn answer_token_request(endpoint: &TcpListener, token: &str) {
        let (mut socket, _) = timeout(DEADLINE, endpoint.accept())
            .await
            .expect("token exchange did not arrive")
            .unwrap();
        // Reply only after the form body arrives; closing early can reset this upload on Windows.
        read_token_request(&mut socket).await;
        let body = format!(r#"{{"access_token":"{token}","token_type":"Bearer"}}"#);
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        socket.write_all(response.as_bytes()).await.unwrap();
    }

    async fn initial_token(
        provider: &ClientCredentialsProvider,
        endpoint: &TcpListener,
    ) -> AccessToken {
        let token = provider.token();
        let (_, token) = tokio::join!(answer_token_request(endpoint, "initial"), token);
        token.unwrap()
    }

    #[tokio::test]
    async fn token_reacquires_after_one_retirement_before_snapshot() {
        let (provider, endpoint) = provider().await;
        let initial = initial_token(&provider, &endpoint).await;
        let (reached, release) = provider.core.queue_snapshot_hook();
        let request = {
            let provider = provider.clone();
            tokio::spawn(async move { provider.token().await })
        };

        timeout(DEADLINE, reached)
            .await
            .expect("token() did not reach snapshot boundary")
            .unwrap();
        assert!(provider.reject(&initial));
        release.send(()).unwrap();

        answer_token_request(&endpoint, "replacement").await;
        let recovered = timeout(DEADLINE, request)
            .await
            .expect("token() did not complete after reacquisition")
            .unwrap()
            .unwrap();
        assert_eq!(recovered.authorization_header(), "Bearer replacement");
    }

    #[tokio::test]
    async fn token_fails_closed_after_two_retirements_before_snapshot() {
        let (provider, endpoint) = provider().await;
        let initial = initial_token(&provider, &endpoint).await;
        let (first_reached, release_first) = provider.core.queue_snapshot_hook();
        let (second_reached, release_second) = provider.core.queue_snapshot_hook();
        let request = {
            let provider = provider.clone();
            tokio::spawn(async move { provider.token().await })
        };

        timeout(DEADLINE, first_reached)
            .await
            .expect("token() did not reach first snapshot boundary")
            .unwrap();
        assert!(provider.reject(&initial));
        release_first.send(()).unwrap();

        answer_token_request(&endpoint, "replacement").await;
        timeout(DEADLINE, second_reached)
            .await
            .expect("retry did not reach second snapshot boundary")
            .unwrap();
        let replacement = provider
            .core
            .current_token()
            .expect("exchange should publish replacement before snapshot");
        assert!(provider.reject(&replacement));
        release_second.send(()).unwrap();

        let error = timeout(DEADLINE, request)
            .await
            .expect("token() did not fail after retry was exhausted")
            .unwrap()
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "client-credentials token is unavailable; retry the call"
        );
    }
}
