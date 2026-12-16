// SPDX-License-Identifier: MIT OR Apache-2.0

//! Downloads of files attached to GitHub markdown (`<web origin>/user-attachments/assets/<id>`).
//!
//! These live on the GitHub web origin, not the API, and redirect to a signed URL on
//! `*.githubusercontent.com`. The download follows at most `MAX_REDIRECTS` redirects by
//! hand so each hop is checked: HTTPS only, only the web origin or
//! `*.githubusercontent.com`, and the token goes to the web origin alone. Bodies stop
//! at `MAX_ATTACHMENT_BYTES`. The transport is a trait so tests can record each hop.

use async_trait::async_trait;
use futures_util::{stream::BoxStream, StreamExt, TryStreamExt};
use harnx_blob_store::media::{ensure_attachments_bucket, AttachmentsBucket};
use reqwest::{
    header::{AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE, LOCATION, USER_AGENT},
    redirect::Policy,
    StatusCode,
};
use std::{fmt, ops::Range, sync::Arc, time::Duration};
use url::Url;

/// The largest attachment read, matching what `attachment_create` stores.
pub const MAX_ATTACHMENT_BYTES: usize = 5 * 1024 * 1024;
/// Redirects followed per download.
pub const MAX_REDIRECTS: usize = 5;
/// The host suffix GitHub serves attachment bytes from after the redirect.
pub const CONTENT_HOST_SUFFIX: &str = ".githubusercontent.com";
/// The web origin for the default API, `https://api.github.com`.
pub const DEFAULT_WEB_ORIGIN: &str = "https://github.com";

/// Under the tool timeout, which also covers the artifact read.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(45);
const AGENT: &str = "harnx-github-pr-tools";
const ATTACHMENT_PATH: [&str; 2] = ["user-attachments", "assets"];

/// The GitHub web side: its origin (for attachment URLs and artifact pages), the
/// transport attachment downloads use and the bucket they're stored in.
#[derive(Clone)]
pub struct GithubWeb {
    /// `None` when the API base isn't `api.github.com` and no web URL was configured;
    /// attachment reads are then refused.
    pub origin: Option<Url>,
    pub transport: Arc<dyn DownloadTransport>,
    /// Replicas for the attachment bucket when this process creates it.
    replicas: usize,
    bucket: Arc<tokio::sync::OnceCell<AttachmentsBucket>>,
}

impl GithubWeb {
    /// The web side with a real HTTP transport.
    pub fn new(origin: Option<Url>, replicas: usize) -> anyhow::Result<Self> {
        Ok(Self::with_transport(
            origin,
            Arc::new(ReqwestTransport::new()?),
            replicas,
        ))
    }

    pub fn with_transport(
        origin: Option<Url>,
        transport: Arc<dyn DownloadTransport>,
        replicas: usize,
    ) -> Self {
        Self {
            origin,
            transport,
            replicas,
            bucket: Arc::default(),
        }
    }

    /// The attachment bucket, created on first use.
    pub async fn bucket(
        &self,
        jetstream: &async_nats::jetstream::Context,
    ) -> anyhow::Result<&AttachmentsBucket> {
        self.bucket
            .get_or_try_init(|| ensure_attachments_bucket(jetstream, self.replicas))
            .await
    }
}

/// One request of a download.
#[derive(Clone)]
pub struct Hop {
    pub url: Url,
    /// Sent as `Authorization: Bearer …` when set.
    pub bearer: Option<String>,
}

impl fmt::Debug for Hop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Hop")
            .field("url", &self.url.as_str())
            .field("bearer", &self.bearer.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// A response body as chunks.
pub type Body = BoxStream<'static, Result<Vec<u8>, String>>;

/// One response, redirects not followed.
pub struct HopResponse {
    pub status: u16,
    pub location: Option<String>,
    pub content_type: Option<String>,
    pub content_length: Option<u64>,
    pub body: Body,
}

/// Sends one request without following redirects.
#[async_trait]
pub trait DownloadTransport: Send + Sync {
    async fn send(&self, hop: Hop) -> Result<HopResponse, String>;
}

/// The real transport.
pub struct ReqwestTransport {
    client: reqwest::Client,
}

impl ReqwestTransport {
    pub fn new() -> anyhow::Result<Self> {
        let client = reqwest::Client::builder()
            .redirect(Policy::none())
            .timeout(DOWNLOAD_TIMEOUT)
            .https_only(true)
            .build()?;
        Ok(Self { client })
    }
}

fn header(response: &reqwest::Response, name: reqwest::header::HeaderName) -> Option<String> {
    response
        .headers()
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

#[async_trait]
impl DownloadTransport for ReqwestTransport {
    async fn send(&self, hop: Hop) -> Result<HopResponse, String> {
        let mut request = self.client.get(hop.url).header(USER_AGENT, AGENT);
        if let Some(token) = hop.bearer {
            request = request.header(AUTHORIZATION, format!("Bearer {token}"));
        }
        let response = request
            .send()
            .await
            .map_err(|error| error.without_url().to_string())?;
        Ok(HopResponse {
            status: response.status().as_u16(),
            location: header(&response, LOCATION),
            content_type: header(&response, CONTENT_TYPE),
            content_length: header(&response, CONTENT_LENGTH).and_then(|v| v.parse().ok()),
            body: response
                .bytes_stream()
                .map_ok(|chunk| chunk.to_vec())
                .map_err(|error| error.without_url().to_string())
                .boxed(),
        })
    }
}

/// Why a download failed.
#[derive(Debug)]
pub enum DownloadError {
    /// A hop went somewhere it may not (not HTTPS, or an unlisted host).
    Refused(String),
    TooManyRedirects,
    /// The file is larger than `MAX_ATTACHMENT_BYTES`; `size` when the server said so.
    TooLarge {
        size: Option<u64>,
    },
    /// A status other than success or redirect.
    Status {
        status: u16,
    },
    Transport(String),
}

impl fmt::Display for DownloadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(reason) => write!(f, "redirect refused: {reason}"),
            Self::TooManyRedirects => write!(f, "more than {MAX_REDIRECTS} redirects"),
            Self::TooLarge { size: Some(size) } => write!(
                f,
                "the file is {size} bytes; at most {MAX_ATTACHMENT_BYTES} can be read"
            ),
            Self::TooLarge { size: None } => {
                write!(f, "the file is over {MAX_ATTACHMENT_BYTES} bytes")
            }
            Self::Status { status } => write!(f, "GitHub answered HTTP {status}"),
            Self::Transport(error) => write!(f, "the download failed: {error}"),
        }
    }
}

/// A downloaded file and its media type.
#[derive(Debug)]
pub struct Downloaded {
    pub bytes: Vec<u8>,
    pub mime_type: String,
}

/// Whether `url` is an attachment URL on `origin`: `<origin>/user-attachments/assets/<id>`,
/// no query or fragment.
pub fn is_attachment_url(url: &Url, origin: &Url) -> bool {
    is_asset_path(url)
        && url.origin() == origin.origin()
        && url.scheme() == "https"
        && url.query().is_none()
        && url.fragment().is_none()
        && url.username().is_empty()
        && url.password().is_none()
}

/// Whether the path is exactly `user-attachments/assets/<id>`.
fn is_asset_path(url: &Url) -> bool {
    let Some(mut segments) = url.path_segments() else {
        return false;
    };
    segments.next() == Some(ATTACHMENT_PATH[0])
        && segments.next() == Some(ATTACHMENT_PATH[1])
        && segments.next().is_some_and(is_asset_id)
        && segments.next().is_none()
}

fn is_asset_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// Whether a redirect may go to `url`: HTTPS on the web origin or a GitHub content host.
fn allowed_hop(url: &Url, origin: &Url) -> Result<(), DownloadError> {
    if url.scheme() != "https" {
        return Err(DownloadError::Refused(format!(
            "{} is not HTTPS",
            url.scheme()
        )));
    }
    let content_host = url.port().is_none()
        && url
            .host_str()
            .is_some_and(|host| host.ends_with(CONTENT_HOST_SUFFIX));
    if url.origin() == origin.origin() || content_host {
        return Ok(());
    }
    Err(DownloadError::Refused(format!(
        "{} is neither the GitHub web origin nor a GitHub content host",
        url.host_str().unwrap_or("a host-less URL")
    )))
}

fn is_redirect(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

/// Download the attachment at `url` (already checked with `is_attachment_url`), sending
/// `token` only to `origin`.
pub async fn download(
    transport: &dyn DownloadTransport,
    url: Url,
    origin: &Url,
    token: &str,
) -> Result<Downloaded, DownloadError> {
    let mut url = url;
    for redirects in 0..=MAX_REDIRECTS {
        allowed_hop(&url, origin)?;
        let bearer = (url.origin() == origin.origin()).then(|| token.to_owned());
        let response = transport
            .send(Hop {
                url: url.clone(),
                bearer,
            })
            .await
            .map_err(DownloadError::Transport)?;
        if !is_redirect(response.status) {
            return read(response).await;
        }
        if redirects == MAX_REDIRECTS {
            break;
        }
        let location = response
            .location
            .ok_or_else(|| DownloadError::Transport("a redirect without Location".into()))?;
        url = url
            .join(&location)
            .map_err(|error| DownloadError::Refused(format!("bad Location: {error}")))?;
    }
    Err(DownloadError::TooManyRedirects)
}

async fn read(response: HopResponse) -> Result<Downloaded, DownloadError> {
    if !StatusCode::from_u16(response.status).is_ok_and(|status| status.is_success()) {
        return Err(DownloadError::Status {
            status: response.status,
        });
    }
    if let Some(size) = response
        .content_length
        .filter(|&size| size > MAX_ATTACHMENT_BYTES as u64)
    {
        return Err(DownloadError::TooLarge { size: Some(size) });
    }
    let mut bytes = Vec::new();
    let mut body = response.body;
    while let Some(chunk) = body.next().await {
        let chunk = chunk.map_err(DownloadError::Transport)?;
        if bytes.len() + chunk.len() > MAX_ATTACHMENT_BYTES {
            return Err(DownloadError::TooLarge { size: None });
        }
        bytes.extend_from_slice(&chunk);
    }
    let mime_type = media_type(response.content_type.as_deref(), &bytes);
    Ok(Downloaded { bytes, mime_type })
}

/// The declared media type without parameters, or one sniffed from the bytes when the
/// server sent none or a generic one.
fn media_type(declared: Option<&str>, bytes: &[u8]) -> String {
    let declared = declared
        .and_then(|value| value.split(';').next())
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| !value.is_empty());
    match declared {
        Some(declared) if declared != "application/octet-stream" => declared,
        _ => sniff(bytes)
            .unwrap_or("application/octet-stream")
            .to_owned(),
    }
}

fn sniff(bytes: &[u8]) -> Option<&'static str> {
    const SIGNATURES: [(&[u8], &str); 5] = [
        (b"\x89PNG\r\n\x1a\n", "image/png"),
        (b"\xff\xd8\xff", "image/jpeg"),
        (b"GIF87a", "image/gif"),
        (b"GIF89a", "image/gif"),
        (b"\x1aE\xdf\xa3", "video/webm"),
    ];
    // RIFF and ISO media files name their type in a box after a 4-byte size or tag.
    const TAG: Range<usize> = 4..8;
    const BRAND: Range<usize> = 8..12;
    let brand = bytes.get(BRAND);
    if bytes.starts_with(b"RIFF") && brand == Some(&b"WEBP"[..]) {
        return Some("image/webp");
    }
    if bytes.get(TAG) == Some(&b"ftyp"[..]) {
        return brand.and_then(iso_media_type);
    }
    SIGNATURES
        .iter()
        .find(|(magic, _)| bytes.starts_with(magic))
        .map(|&(_, mime)| mime)
}

/// The video type of an ISO media major brand; AVIF, HEIC and M4A share `ftyp`, so no others.
fn iso_media_type(brand: &[u8]) -> Option<&'static str> {
    match brand {
        b"qt  " => Some("video/quicktime"),
        b"isom" | b"iso2" | b"iso4" | b"iso5" | b"iso6" | b"mp41" | b"mp42" | b"avc1" | b"M4V "
        | b"dash" => Some("video/mp4"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn origin() -> Url {
        Url::parse(DEFAULT_WEB_ORIGIN).unwrap()
    }

    #[test]
    fn attachment_urls_are_exact() {
        let ok = Url::parse("https://github.com/user-attachments/assets/1a2b-3c").unwrap();
        assert!(is_attachment_url(&ok, &origin()));
        for bad in [
            "http://github.com/user-attachments/assets/1a2b",
            "https://evil.example/user-attachments/assets/1a2b",
            "https://github.com/user-attachments/assets/1a2b?x=1",
            "https://github.com/user-attachments/assets/",
            "https://github.com/user-attachments/assets/a/b",
            "https://github.com/o/r/assets/1a2b",
            "https://user:pw@github.com/user-attachments/assets/1a2b",
        ] {
            assert!(
                !is_attachment_url(&Url::parse(bad).unwrap(), &origin()),
                "{bad}"
            );
        }
    }

    #[test]
    fn hops_stay_on_github() {
        let ok = |url: &str| allowed_hop(&Url::parse(url).unwrap(), &origin()).is_ok();
        assert!(ok("https://github.com/x"));
        assert!(ok("https://objects.githubusercontent.com/x"));
        assert!(!ok("http://objects.githubusercontent.com/x"));
        assert!(!ok("https://objects.githubusercontent.com:8443/x"));
        assert!(!ok("https://githubusercontent.com.evil.example/x"));
        assert!(!ok("https://api.github.com/x"));
    }

    #[test]
    fn media_types_are_declared_or_sniffed() {
        assert_eq!(media_type(Some("Image/PNG; charset=x"), b""), "image/png");
        assert_eq!(
            media_type(Some("application/octet-stream"), b"\x89PNG\r\n\x1a\nrest"),
            "image/png"
        );
        assert_eq!(media_type(None, b"\0\0\0\x18ftypmp42"), "video/mp4");
        assert_eq!(media_type(None, b"RIFF\0\0\0\0WEBPVP8 "), "image/webp");
        assert_eq!(media_type(None, b"\0\0\0\x14ftypqt  "), "video/quicktime");
        for brand in ["avif", "avis", "heic", "heix", "mif1", "M4A "] {
            let bytes = format!("\0\0\0\x18ftyp{brand}");
            assert_eq!(
                media_type(None, bytes.as_bytes()),
                "application/octet-stream",
                "{brand}"
            );
        }
        assert_eq!(media_type(None, b"plain"), "application/octet-stream");
    }
}
