//! Bounded specification loading from a local file or an
//! operator-configured URL.
//!
//! This is the startup seam between source selection and pure
//! normalization: [`load_document`] hands either source to
//! [`SpecDocument::parse`](crate::document::SpecDocument::parse), and the
//! catalog pipeline is unchanged. The CLI and hosting layers (T3/T4) choose
//! a source, build a [`SpecFetchPolicy`], and call in; no dispatch, toolset
//! or hosting lives here.
//!
//! [`SpecSource::Local`] reads from disk under [`LoadLimits::max_bytes`].
//! It never builds an HTTP client, reads OAuth or TLS material, or touches
//! the network, so listing a local specification stays fully offline.
//!
//! [`SpecSource::Remote`] fetches once at startup: bounded response bytes
//! and total time, no redirects (a 3xx is an error) and no ambient proxies,
//! and no credentials of any kind — no `Authorization` header, no OAuth
//! token or secret, and no API client certificate. The fetch client may
//! share the operator-configured CA with the API/token clients, nothing
//! else. Scheme, host, destination and DNS policy live in
//! [`policy`](self::policy); fetch diagnostics are redacted to at most the
//! URL's scheme, host and port.

use std::{
    collections::HashSet,
    io::Read,
    path::{Path, PathBuf},
    time::Duration,
};

use harnx_http_auth::{
    net::AddressClass,
    tls::{credentialed_client_builder, TlsPaths},
};
use url::Url;

use crate::{
    destination::guarded_client,
    document::SpecDocument,
    error::{SpecError, SpecResult},
};

mod policy;

pub use policy::SpecFetchPolicy;
use policy::{classify_destination, has_host, FetchDestination};

/// Default cap on source bytes and on decoded YAML string and key bytes.
pub const DEFAULT_MAX_SPEC_BYTES: usize = 8 * 1024 * 1024;

/// Default total time allowed for one remote specification fetch.
pub const DEFAULT_FETCH_TIMEOUT_SECONDS: u64 = 30;

/// Size and time bounds for one specification load.
#[derive(Clone, Copy, Debug)]
pub struct LoadLimits {
    /// Cap on bytes read from a local file or remote response. YAML also
    /// applies this cap to the combined UTF-8 bytes of decoded strings and
    /// keys, including copies created by aliases, and limits decoded values
    /// as documented by [`SpecDocument::from_yaml`].
    pub max_bytes: usize,
    /// Total time budget for one remote fetch, from connection setup
    /// through the final response byte. Local reads are unbounded in time:
    /// they touch no network and no clock.
    pub fetch_timeout: Duration,
}

impl Default for LoadLimits {
    fn default() -> Self {
        Self {
            max_bytes: DEFAULT_MAX_SPEC_BYTES,
            fetch_timeout: Duration::from_secs(DEFAULT_FETCH_TIMEOUT_SECONDS),
        }
    }
}

/// Where a specification comes from.
#[derive(Clone, Debug)]
pub enum SpecSource {
    /// A local file, read from disk without any network access.
    Local(PathBuf),
    /// An operator-configured URL, fetched once at startup under
    /// [`SpecFetchPolicy`] and [`LoadLimits`].
    Remote(Url),
}

impl SpecSource {
    /// A local specification file.
    pub fn local(path: impl Into<PathBuf>) -> Self {
        Self::Local(path.into())
    }

    /// Parse a configured spec URL, rejecting anything that is not an
    /// http(s) URL with a host. The full shape and destination policy is
    /// enforced by [`load_document`].
    pub fn remote(url: &str) -> SpecResult<Self> {
        let url = Url::parse(url)
            .map_err(|error| SpecError::load(format!("spec URL is not valid: {error}")))?;
        if !has_host(&url) {
            return Err(SpecError::load(
                "spec URL must use the http or https scheme and name a host",
            ));
        }
        Ok(Self::Remote(url))
    }
}

// The startup seam the tool server calls for both sources.
/// Load a specification from either source into a [`SpecDocument`] for the
/// unchanged normalization pipeline.
///
/// The local branch performs no network I/O, builds no HTTP client and
/// reads no OAuth or TLS material — offline local listing depends on that.
/// The remote branch fetches once under `policy` and `limits`.
pub async fn load_document(
    source: &SpecSource,
    policy: &SpecFetchPolicy,
    limits: &LoadLimits,
) -> SpecResult<SpecDocument> {
    match source {
        SpecSource::Local(path) => load_local(path, limits),
        SpecSource::Remote(url) => {
            let destination = classify_destination(url, policy)?;
            fetch_remote(url, &destination, policy, limits).await
        }
    }
}

// qual:allow(iosp) — the cap is the read: the take bound and the size
// comparison must sit around the one bounded read, or the file's size
// before reading would be trusted.
/// Bounded local read. The size observed before reading is never trusted:
/// the file is read through a `take` cap one byte past the limit, so a file
/// that grows while being read still fails instead of reading unbounded.
fn load_local(path: &Path, limits: &LoadLimits) -> SpecResult<SpecDocument> {
    let file = std::fs::File::open(path)?;
    let mut bytes = Vec::new();
    file.take(limits.max_bytes.saturating_add(1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > limits.max_bytes {
        return Err(SpecError::load(format!(
            "local specification {} is above the {}-byte limit",
            path.display(),
            limits.max_bytes
        )));
    }
    SpecDocument::parse_with_yaml_byte_limit(&bytes, limits.max_bytes)
}

// qual:allow(iosp) — the fetch is one bounded pipeline: client setup, the
// status decision and the byte cap must stay in one place so the limit
// guards can never be skipped between stages.
async fn fetch_remote(
    url: &Url,
    destination: &FetchDestination,
    policy: &SpecFetchPolicy,
    limits: &LoadLimits,
) -> SpecResult<SpecDocument> {
    let client = fetch_client(policy, destination, limits).await?;
    let mut response = client
        .get(url.clone())
        .send()
        .await
        .map_err(|error| SpecError::load(remote_failure(&destination.origin, &error)))?;
    let status = response.status();
    if status.is_redirection() {
        return Err(SpecError::load(format!(
            "spec fetch from {} received HTTP {status} and redirects are never followed; configure the specification's final URL directly",
            destination.origin
        )));
    }
    if !status.is_success() {
        return Err(SpecError::load(format!(
            "spec fetch from {} returned HTTP {status}",
            destination.origin
        )));
    }
    if let Some(length) = response.content_length() {
        if length > limits.max_bytes as u64 {
            return Err(SpecError::load(format!(
                "spec fetch from {} declares {length} bytes, above the {}-byte limit",
                destination.origin, limits.max_bytes
            )));
        }
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| SpecError::load(remote_failure(&destination.origin, &error)))?
    {
        if chunk.len() > limits.max_bytes.saturating_sub(bytes.len()) {
            return Err(SpecError::load(format!(
                "spec fetch from {} exceeded the {}-byte limit",
                destination.origin, limits.max_bytes
            )));
        }
        bytes.extend_from_slice(&chunk);
    }
    SpecDocument::parse_with_yaml_byte_limit(&bytes, limits.max_bytes)
}

/// The shared TLS builder reads its CA file synchronously and documents
/// that it runs on a blocking thread; keep that contract so no synchronous
/// file read happens on the async path.
async fn fetch_client(
    policy: &SpecFetchPolicy,
    destination: &FetchDestination,
    limits: &LoadLimits,
) -> SpecResult<reqwest::Client> {
    let ca = policy.ca().map(PathBuf::from);
    let allowed_classes = destination.allowed_classes.clone();
    let fetch_timeout = limits.fetch_timeout;
    tokio::task::spawn_blocking(move || build_fetch_client(ca, allowed_classes, fetch_timeout))
        .await
        .map_err(|_| SpecError::load("spec fetch setup did not complete"))?
}

fn build_fetch_client(
    ca: Option<PathBuf>,
    allowed_classes: HashSet<AddressClass>,
    fetch_timeout: Duration,
) -> SpecResult<reqwest::Client> {
    // No client identity and no credentials: the spec fetch client shares
    // at most the configured CA with the API/token clients — never their
    // certificate, tokens or secrets. Redirects are disabled and proxies
    // ignored by the shared builder.
    let builder = credentialed_client_builder(&TlsPaths {
        cert: None,
        key: None,
        ca: ca.as_deref(),
    })
    .map_err(|_| SpecError::load("spec fetch TLS CA could not be loaded"))?;
    let client = guarded_client(builder, allowed_classes)
        .timeout(fetch_timeout)
        .build()
        .map_err(|_| SpecError::load("spec fetch client could not be built"))?;
    Ok(client)
}

/// Redacted reqwest failure text. Reqwest's own `Display` embeds the full
/// request URL (path and query included), so only static categories and
/// the shared resolver's static refusals are surfaced.
fn remote_failure(origin: &str, error: &reqwest::Error) -> String {
    if let Some(refusal) = static_dns_refusal(error) {
        return format!("spec fetch from {origin}: {refusal}");
    }
    let category = if error.is_timeout() {
        "timed out"
    } else if error.is_connect() {
        "connection failed"
    } else {
        "network request failed"
    };
    format!("spec fetch from {origin} {category}")
}

/// Static error texts of the shared guarded resolver; identifying them in
/// the error chain lets a policy refusal say so without echoing the URL.
const STATIC_DNS_ERRORS: [&str; 4] = [
    "dns resolution rejected: disallowed address",
    "dns resolution rejected: blocked host",
    "dns resolution failed",
    "dns lookup timed out",
];

fn static_dns_refusal(error: &reqwest::Error) -> Option<&'static str> {
    let mut source: Option<&dyn std::error::Error> = Some(error);
    while let Some(error) = source {
        let text = error.to_string();
        if let Some(found) = STATIC_DNS_ERRORS
            .iter()
            .find(|candidate| **candidate == text)
        {
            return Some(found);
        }
        source = error.source();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::SpecKind;

    const SPEC: &str = r#"{"swagger": "2.0", "paths": {}}"#;

    #[test]
    fn local_read_enforces_byte_limit() {
        harnx_core::require_nextest();
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), SPEC).unwrap();
        let tight = LoadLimits {
            max_bytes: 4,
            ..LoadLimits::default()
        };
        let error = load_local(file.path(), &tight).unwrap_err().to_string();
        assert!(error.contains("4-byte limit"), "{error}");
        let exact = LoadLimits {
            max_bytes: SPEC.len(),
            ..LoadLimits::default()
        };
        assert_eq!(
            load_local(file.path(), &exact).unwrap().kind,
            SpecKind::Swagger2
        );
    }

    #[test]
    fn local_yaml_bounds_decoded_alias_text() {
        harnx_core::require_nextest();
        let text = "ordinary spec prose ".repeat(4);
        let source = format!(
            "openapi: 3.0.1\npaths: {{}}\nx-text: &text \"{text}\"\nx-list: [*text, *text]\n"
        );
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), &source).unwrap();
        let limits = LoadLimits {
            max_bytes: source.len(),
            ..LoadLimits::default()
        };
        let error = load_local(file.path(), &limits).unwrap_err().to_string();
        assert!(error.contains("decoded YAML exceeds the limit"), "{error}");
        assert!(error.contains("bytes of strings and keys"), "{error}");

        let document = load_local(file.path(), &LoadLimits::default()).unwrap();
        assert_eq!(document.root["x-list"], serde_json::json!([text, text]));
    }

    #[test]
    fn remote_source_rejects_non_http_schemes_and_hostless_urls() {
        harnx_core::require_nextest();
        assert!(SpecSource::remote("ftp://example.com/spec.json").is_err());
        assert!(SpecSource::remote("/opt/spec.json").is_err());
        assert!(SpecSource::remote("http://:80/spec.json").is_err());
        assert!(SpecSource::remote("https://example.com/spec.json").is_ok());
    }
}
