// SPDX-License-Identifier: MIT OR Apache-2.0

//! The optional separate origin that serves attachment previews.
//!
//! With `serve_attachment_base` configured, a preview of a risky attachment
//! type is redirected to `<base>v1/cid/<exp>/<sig>/<encoded-cid>` on a second
//! listener. The path carries the credential: `exp` is a Unix-seconds expiry
//! and `sig` is the unpadded base64url HMAC-SHA256 of
//! `"harnx-serve-attachment-v1\n" + exp + "\n" + cid`, keyed by an
//! operator-supplied secret that every replica shares. This module resolves
//! the settings and the secret at startup and signs and verifies those
//! tokens, and [`serve`] answers requests on the attachment listener.
//!
//! Settings: `serve_attachment_base` and `serve_attachment_addr` follow the
//! usual config.yaml, environment, CLI order. The secret comes from
//! `HARNX_SERVE_ATTACHMENT_SECRET` or from a file named by
//! `HARNX_SERVE_ATTACHMENT_SECRET_FILE` / `--attachment-secret-file`.

use std::{
    fmt,
    io::Read,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{anyhow, bail, ensure, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use harnx_runtime::{
    config::{serve_attachment_addr, Config},
    web_url::normalize_public_url,
};
use hmac::{Hmac, KeyInit, Mac};
use reqwest::Url;
use sha2::Sha256;

mod listener;

#[cfg(test)]
pub(crate) use listener::host_matches;
pub(crate) use listener::serve;
pub use listener::ATTACHMENT_HEADERS;

/// Environment variable holding the signing secret itself.
pub const SECRET_ENV: &str = "HARNX_SERVE_ATTACHMENT_SECRET";
/// Environment variable naming a file that holds the signing secret.
pub const SECRET_FILE_ENV: &str = "HARNX_SERVE_ATTACHMENT_SECRET_FILE";
/// How long a signed link stays valid.
pub const TOKEN_LIFETIME_SECS: u64 = 600;
/// Shortest accepted secret, after trimming.
pub const MIN_SECRET_BYTES: usize = 32;
/// Largest accepted secret file.
const MAX_SECRET_FILE_BYTES: u64 = 4096;
/// Query an expired link bounces back to the primary with. Only a server with
/// an attachment origin treats it as a preview; any other server, including
/// one from before this feature, serves the blob as a sandboxed download.
pub const REFRESH_QUERY: &str = "preview=refresh";
/// Domain separation for the signed message.
const SIGNING_CONTEXT: &str = "harnx-serve-attachment-v1";

type HmacSha256 = Hmac<Sha256>;

/// What [`AttachmentOrigin::verify`] makes of a token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Authentic and not past its expiry.
    Valid,
    /// Authentic but `now` is past its expiry.
    Expired,
    /// Malformed or not signed with this secret for this CID and expiry.
    Invalid,
}

/// Where the signing secret may come from. Blank values count as unset.
#[derive(Clone, Default)]
pub struct SecretInputs {
    /// `HARNX_SERVE_ATTACHMENT_SECRET`.
    pub direct: Option<String>,
    /// `HARNX_SERVE_ATTACHMENT_SECRET_FILE`.
    pub file_env: Option<PathBuf>,
    /// `--attachment-secret-file`. Wins over `file_env`.
    pub file_cli: Option<PathBuf>,
}

impl fmt::Debug for SecretInputs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecretInputs")
            .field("direct", &self.direct.as_ref().map(|_| "[REDACTED]"))
            .field("file_env", &self.file_env)
            .field("file_cli", &self.file_cli)
            .finish()
    }
}

impl SecretInputs {
    /// Read the environment variables and add the CLI flag's value.
    pub fn from_env(cli_file: Option<PathBuf>) -> Self {
        let blank = |value: &std::ffi::OsStr| value.to_string_lossy().trim().is_empty();
        Self {
            direct: std::env::var(SECRET_ENV)
                .ok()
                .filter(|value| !value.trim().is_empty()),
            file_env: std::env::var_os(SECRET_FILE_ENV)
                .filter(|value| !blank(value))
                .map(PathBuf::from),
            file_cli: cli_file.filter(|path| !blank(path.as_os_str())),
        }
    }

    fn file(&self) -> Option<(&Path, &'static str)> {
        match (&self.file_cli, &self.file_env) {
            (Some(path), _) => Some((path, "--attachment-secret-file")),
            (None, Some(path)) => Some((path, SECRET_FILE_ENV)),
            (None, None) => None,
        }
    }
}

/// Where an [`AttachmentOrigin`] reads the time when it signs or checks a
/// link. Tests swap in a manual clock so expiry is checked without waiting.
#[derive(Clone, Debug, Default)]
pub enum AttachmentClock {
    /// The system clock.
    #[default]
    System,
    /// A clock that reads the shared value, in Unix seconds.
    Manual(Arc<AtomicU64>),
}

impl AttachmentClock {
    /// A manual clock starting at `now` and the handle that moves it.
    pub fn manual(now: u64) -> (Self, Arc<AtomicU64>) {
        let handle = Arc::new(AtomicU64::new(now));
        (Self::Manual(Arc::clone(&handle)), handle)
    }

    /// The current time in Unix seconds.
    pub fn now(&self) -> u64 {
        match self {
            Self::System => unix_now(),
            Self::Manual(now) => now.load(Ordering::SeqCst),
        }
    }
}

/// The resolved attachment-origin settings plus the signing key.
#[derive(Clone)]
pub struct AttachmentOrigin {
    base: Url,
    addr: SocketAddr,
    public_url: String,
    /// HMAC state already keyed with the secret; cloned for each token.
    keyed_mac: HmacSha256,
    clock: AttachmentClock,
}

impl fmt::Debug for AttachmentOrigin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AttachmentOrigin")
            .field("base", &self.base.as_str())
            .field("addr", &self.addr)
            .field("public_url", &self.public_url)
            .field("key", &"[REDACTED]")
            .field("clock", &self.clock)
            .finish()
    }
}

impl AttachmentOrigin {
    /// Resolve the settings in `config` (already merged with the environment
    /// and CLI overrides) and the secret from the environment and the
    /// `--attachment-secret-file` value.
    ///
    /// `Ok(None)` means no attachment origin is configured. A partial or
    /// invalid configuration is an error, so the server never starts
    /// half-protected.
    pub fn from_config(config: &Config, cli_secret_file: Option<PathBuf>) -> Result<Option<Self>> {
        Self::resolve(config, &SecretInputs::from_env(cli_secret_file))
    }

    /// [`Self::from_config`] with the secret sources supplied by the caller.
    pub fn resolve(config: &Config, secret: &SecretInputs) -> Result<Option<Self>> {
        let base = non_blank(config.serve_attachment_base.as_deref());
        let addr = non_blank(config.serve_attachment_addr.as_deref());
        let file = secret.file();
        ensure!(
            secret.direct.is_none() || file.is_none(),
            "set the attachment secret with either {SECRET_ENV} or a secret file, not both"
        );
        let Some(base) = base else {
            ensure!(
                addr.is_none() && secret.direct.is_none() && file.is_none(),
                "serve_attachment_addr and the attachment secret need serve_attachment_base"
            );
            return Ok(None);
        };
        let secret = load_secret(secret.direct.as_deref(), file)?;
        // `serve_attachment_addr` supplies the default and treats blank as unset.
        let addr = addr.unwrap_or_else(|| serve_attachment_addr(config));
        let addr = addr.parse::<SocketAddr>().map_err(|_| {
            anyhow!("serve_attachment_addr must be a socket address such as 127.0.0.1:8001")
        })?;
        let public_url = normalize_public_url(config.serve_public_url.as_deref())?
            .ok_or_else(|| anyhow!("serve_attachment_base needs serve_public_url, so the attachment host can be checked against it"))?;
        Self::new(&base, addr, &public_url, &secret).map(Some)
    }

    /// Build an origin from already-separated values, checking them the way
    /// [`Self::resolve`] does. For tests that need an origin without the
    /// environment.
    pub fn new(base: &str, addr: SocketAddr, public_url: &str, secret: &str) -> Result<Self> {
        let base = attachment_base(base, public_url)?;
        let public_url = normalize_public_url(Some(public_url))?
            .ok_or_else(|| anyhow!("serve_public_url is required"))?;
        let secret = validate_secret(secret, "the attachment secret")?;
        let keyed_mac = HmacSha256::new_from_slice(secret.as_bytes())
            .map_err(|_| anyhow!("the attachment secret is not a usable HMAC key"))?;
        Ok(Self {
            base,
            addr,
            public_url,
            keyed_mac,
            clock: AttachmentClock::System,
        })
    }

    /// Replace the clock used by [`Self::now`]. For tests.
    // qual:test_helper
    #[must_use]
    pub fn with_clock(mut self, clock: AttachmentClock) -> Self {
        self.clock = clock;
        self
    }

    /// The current time from this origin's clock, in Unix seconds.
    pub fn now(&self) -> u64 {
        self.clock.now()
    }

    // qual:allow(dry, boilerplate) reason: "read-only accessor: the settings are validated together at construction, so the fields stay private"
    /// The attachment origin's root URL, with a trailing slash.
    pub fn base(&self) -> &Url {
        &self.base
    }

    // qual:allow(dry, boilerplate) reason: "read-only accessor: the settings are validated together at construction, so the fields stay private"
    /// Where the attachment listener binds.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    // qual:allow(dry, boilerplate) reason: "read-only accessor: the settings are validated together at construction, so the fields stay private"
    /// The normalized `serve_public_url` (no trailing slash, any path prefix
    /// kept), where an expired link sends the browser for a fresh one.
    pub fn public_url(&self) -> &str {
        &self.public_url
    }

    /// Sign `cid` (the canonical `cid:` string) for [`TOKEN_LIFETIME_SECS`]
    /// from `now`, in Unix seconds. Returns the expiry and the signature.
    pub fn sign(&self, cid: &str, now: u64) -> (u64, String) {
        let exp = now.saturating_add(TOKEN_LIFETIME_SECS);
        let sig = URL_SAFE_NO_PAD.encode(self.mac(exp, cid).finalize().into_bytes());
        (exp, sig)
    }

    /// Check a token. The signature comes first, in constant time, so any
    /// signature failure is [`Verdict::Invalid`] whatever the expiry; only an
    /// authentic token is compared with `now`.
    pub fn verify(&self, exp: u64, sig: &str, cid: &str, now: u64) -> Verdict {
        let Ok(sig) = URL_SAFE_NO_PAD.decode(sig) else {
            return Verdict::Invalid;
        };
        if self.mac(exp, cid).verify_slice(&sig).is_err() {
            return Verdict::Invalid;
        }
        if now > exp {
            Verdict::Expired
        } else {
            Verdict::Valid
        }
    }

    /// A signed link to `cid` on the attachment origin, valid for
    /// [`TOKEN_LIFETIME_SECS`] from [`Self::now`]:
    /// `<base>v1/cid/<exp>/<sig>/<encoded-cid>`.
    pub fn signed_url(&self, cid: &harnx_core::cid_url::CidUrl) -> String {
        let canonical = cid.to_string();
        let (exp, sig) = self.sign(&canonical, self.now());
        format!("{}v1/cid/{exp}/{sig}/{}", self.base, encode_cid(&canonical))
    }

    /// Where an expired link sends the browser for a fresh one: the primary
    /// `/v1/cid` route with [`REFRESH_QUERY`] under the normalized
    /// `serve_public_url`, path prefix included.
    pub fn refresh_url(&self, cid: &harnx_core::cid_url::CidUrl) -> String {
        format!(
            "{}/v1/cid/{}?{REFRESH_QUERY}",
            self.public_url,
            encode_cid(&cid.to_string())
        )
    }

    fn mac(&self, exp: u64, cid: &str) -> HmacSha256 {
        let mut mac = self.keyed_mac.clone();
        mac.update(format!("{SIGNING_CONTEXT}\n{exp}\n{cid}").as_bytes());
        mac
    }
}

/// Percent-encode a canonical `cid:` string as one path segment, the way
/// links to the primary `/v1/cid/` route are encoded.
pub fn encode_cid(cid: &str) -> String {
    percent_encoding::utf8_percent_encode(cid, percent_encoding::NON_ALPHANUMERIC).to_string()
}

/// Seconds since the Unix epoch.
pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

fn non_blank(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// The secret from whichever single source is set.
fn load_secret(direct: Option<&str>, file: Option<(&Path, &'static str)>) -> Result<String> {
    match (direct, file) {
        (Some(direct), None) => validate_secret(direct, SECRET_ENV),
        (None, Some((path, source))) => read_secret_file(path, source),
        _ => bail!(
            "serve_attachment_base needs a signing secret: set {SECRET_ENV}, {SECRET_FILE_ENV} or --attachment-secret-file"
        ),
    }
}

/// Check the base like harnx-review's attachment base, plus the root-path and
/// required-public-URL rules. Errors never repeat the value: it may carry
/// credentials.
fn attachment_base(raw: &str, public_url: &str) -> Result<Url> {
    let base = Url::parse(raw.trim())
        .map_err(|error| anyhow!("serve_attachment_base is not a URL: {error}"))?;
    let public = Url::parse(public_url).context("serve_public_url is not a URL")?;
    let loopback = match base.host() {
        Some(url::Host::Domain(domain)) => domain == "localhost",
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    ensure!(
        (base.scheme() == "https" || base.scheme() == "http" && loopback)
            && base.has_host()
            && base.username().is_empty()
            && base.password().is_none()
            && base.query().is_none()
            && base.fragment().is_none()
            && !base.host_str().is_some_and(|host| host.contains('*')),
        "serve_attachment_base must be HTTPS (or loopback HTTP), without credentials, query or fragment"
    );
    ensure!(
        base.path() == "/",
        "serve_attachment_base must be a root origin with no path"
    );
    ensure!(
        base.host() != public.host(),
        "serve_attachment_base must use a host other than serve_public_url's, so attachments never run on the Web UI's host"
    );
    Ok(base)
}

/// Trim and check a secret. Errors name `what` and never include the value.
fn validate_secret(raw: &str, what: &str) -> Result<String> {
    let secret = raw.trim();
    ensure!(!secret.is_empty(), "{what} is empty");
    ensure!(
        !secret.chars().any(char::is_control),
        "{what} contains control characters"
    );
    ensure!(
        secret.len() >= MIN_SECRET_BYTES,
        "{what} must be at least {MIN_SECRET_BYTES} bytes"
    );
    Ok(secret.to_string())
}

/// Read a secret file, at most [`MAX_SECRET_FILE_BYTES`], as UTF-8. Errors
/// name the source of the path but never the path's contents.
fn read_secret_file(path: &Path, source: &str) -> Result<String> {
    let what = format!("the attachment secret file ({source})");
    let file = std::fs::File::open(path)
        .map_err(|error| anyhow!("{what} can't be opened: {}", error.kind()))?;
    let mut bytes = Vec::new();
    file.take(MAX_SECRET_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| anyhow!("{what} can't be read: {}", error.kind()))?;
    ensure!(
        bytes.len() as u64 <= MAX_SECRET_FILE_BYTES,
        "{what} is larger than {MAX_SECRET_FILE_BYTES} bytes"
    );
    let text = String::from_utf8(bytes).map_err(|_| anyhow!("{what} isn't valid UTF-8"))?;
    validate_secret(&text, &what)
}
