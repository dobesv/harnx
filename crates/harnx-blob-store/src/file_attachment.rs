//! Store one file's exact bytes as a session attachment.
//!
//! The caller reads the file, which may happen in another process: the
//! filesystem server reads local files itself, while a gateway receives bytes
//! a sandbox read. Nothing here touches the filesystem.

use std::path::{Path, PathBuf};

use anyhow::Context as _;
use async_nats::jetstream;
use harnx_core::attachments::cid_for_bytes_with_session;
use harnx_core::cid_url::{CidUrl, SessionRef};
use harnx_core::text_mime::is_text_mime_type;
use mime_guess::mime::{self, Mime};

use crate::media::{put_media_with_chunk_limit, MediaBlob};

const OCTET_STREAM: &str = "application/octet-stream";
const PLAIN_TEXT: &str = "text/plain";

/// Longest accepted MIME type. It is stored in the object metadata, which has
/// to fit in one message.
const MAX_MIME_TYPE_BYTES: usize = 255;

/// How much of a rejected MIME type the error message repeats.
const MAX_QUOTED_CHARS: usize = 100;

/// A file to store. `path` is only used for its extension.
pub struct FileUpload {
    pub path: PathBuf,
    pub mime_type: Option<String>,
    pub bytes: Vec<u8>,
}

/// What was stored, and the URL that reads it back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredFile {
    pub url: CidUrl,
    pub mime_type: String,
    pub size: usize,
}

/// Why a file was not stored. The first two are the caller's to fix.
#[derive(Debug)]
pub enum StoreFileError {
    InvalidMimeType(String),
    NotUtf8(String),
    Storage(anyhow::Error),
}

impl std::fmt::Display for StoreFileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidMimeType(value) => write!(
                f,
                "Invalid mime_type {value:?}: expected type/subtype, for example text/html"
            ),
            Self::NotUtf8(value) => write!(
                f,
                "mime_type {value} is a text type, but the file is not valid UTF-8. \
                 Omit mime_type or use a binary type such as {OCTET_STREAM}"
            ),
            Self::Storage(error) => write!(f, "Cannot store attachment: {error:#}"),
        }
    }
}

impl std::error::Error for StoreFileError {}

/// Stores files under a session in the attachments bucket.
#[derive(Clone)]
pub struct FileAttachmentStore {
    jetstream: jetstream::Context,
    replicas: usize,
}

impl FileAttachmentStore {
    /// `replicas` is the replica count for the attachments bucket. An existing
    /// bucket with fewer is raised to it, and one with more is left alone.
    pub fn new(jetstream: jetstream::Context, replicas: usize) -> Self {
        Self {
            jetstream,
            replicas,
        }
    }

    /// Store `upload` for `session` and return its URL. The caller must take
    /// `session` from a trusted source, not from tool arguments.
    pub async fn store(
        &self,
        session: &SessionRef,
        upload: FileUpload,
    ) -> Result<StoredFile, StoreFileError> {
        let owner = session.clone();
        // Validating, encoding and hashing a large file would stall the
        // runtime's other tasks.
        let (stored, bytes) = tokio::task::spawn_blocking(move || identify(&owner, upload))
            .await
            .map_err(|error| StoreFileError::Storage(error.into()))??;
        // Takes the bytes, so they are freed before the activity update.
        self.put(&stored, bytes)
            .await
            .map_err(StoreFileError::Storage)?;
        // The attachment is already readable, so a failed activity update
        // must not turn the call into an error.
        if let Err(error) = crate::touch_activity(&self.jetstream, &session.owner()).await {
            log::warn!("stored attachment but could not update session activity: {error:#}");
        }
        Ok(stored)
    }

    async fn put(&self, stored: &StoredFile, bytes: Vec<u8>) -> anyhow::Result<()> {
        // Opened per call so that a bucket deleted while the server runs is
        // created again.
        let store = crate::create_or_open_attachments_bucket(&self.jetstream, self.replicas)
            .await
            .context("open attachment storage")?;
        let blob = MediaBlob {
            url: &stored.url,
            bytes: &bytes,
            mime_type: &stored.mime_type,
        };
        let max_payload = self.jetstream.client().server_info().max_payload;
        put_media_with_chunk_limit(&store, blob, max_payload).await
    }
}

fn identify(
    session: &SessionRef,
    upload: FileUpload,
) -> Result<(StoredFile, Vec<u8>), StoreFileError> {
    let FileUpload {
        path,
        mime_type,
        bytes,
    } = upload;
    let mime_type = select_mime_type(&path, mime_type.as_deref(), &bytes)?;
    let url = media_url(session, &mime_type, &bytes).map_err(StoreFileError::Storage)?;
    let stored = StoredFile {
        url,
        mime_type,
        size: bytes.len(),
    };
    Ok((stored, bytes))
}

/// The worker rejects a hydrated attachment whose digest isn't the hash of
/// this data URL, so hashing the raw bytes instead would make a URL that reads
/// back here but fails in a prompt.
fn media_url(session: &SessionRef, mime_type: &str, bytes: &[u8]) -> anyhow::Result<CidUrl> {
    CidUrl::parse(&cid_for_bytes_with_session(session, mime_type, bytes))
}

/// Choose the MIME type to store: `explicit` when given, else the type
/// `path`'s extension suggests, corrected by whether `bytes` are UTF-8.
///
/// The correction matters because extensions are ambiguous. `.ts` maps to an
/// MPEG video type, and readers that show text would refuse a TypeScript file
/// stored as one.
pub fn select_mime_type(
    path: &Path,
    explicit: Option<&str>,
    bytes: &[u8],
) -> Result<String, StoreFileError> {
    let is_utf8 = std::str::from_utf8(bytes).is_ok();
    if let Some(value) = explicit {
        let parsed = parse_explicit(value)?;
        if is_text_mime_type(parsed.as_ref()) && !is_utf8 {
            return Err(StoreFileError::NotUtf8(parsed.to_string()));
        }
        return Ok(parsed.to_string());
    }
    let extension = path.extension().and_then(|name| name.to_str());
    let guess = mime_guess::from_ext(extension.unwrap_or_default()).first();
    Ok(match (guess, is_utf8) {
        (Some(guess), utf8) if is_text_mime_type(guess.as_ref()) == utf8 => guess.to_string(),
        (_, true) => PLAIN_TEXT.to_string(),
        (_, false) => OCTET_STREAM.to_string(),
    })
}

fn parse_explicit(value: &str) -> Result<Mime, StoreFileError> {
    let invalid =
        || StoreFileError::InvalidMimeType(value.chars().take(MAX_QUOTED_CHARS).collect());
    let parsed: Mime = value.trim().parse().map_err(|_| invalid())?;
    // The parser accepts wildcards and an empty subtype.
    let concrete = [parsed.type_(), parsed.subtype()]
        .iter()
        .all(|name| *name != mime::STAR && !name.as_str().is_empty());
    // A parameter containing the data URL separator would move the point
    // where readers split the type from the data.
    let separable = !parsed.as_ref().to_ascii_lowercase().contains(";base64");
    if !concrete || !separable || parsed.as_ref().len() > MAX_MIME_TYPE_BYTES {
        return Err(invalid());
    }
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOT_UTF8: &[u8] = b"<p>caf\xe9</p>";

    fn selected(path: &str, explicit: Option<&str>, bytes: &[u8]) -> String {
        select_mime_type(Path::new(path), explicit, bytes).expect("a MIME type")
    }

    #[test]
    fn mime_type_follows_the_name_corrected_by_the_bytes() {
        for (path, bytes, expected) in [
            ("page.html", "<p>é</p>".as_bytes(), "text/html"),
            ("PAGE.HTML", b"<p>", "text/html"),
            ("page.html", NOT_UTF8, OCTET_STREAM),
            ("data.json", b"{}", "application/json"),
            ("data.json", b"\xff", OCTET_STREAM),
            ("graph.jsonld", b"{}", "application/ld+json"),
            ("graph.jsonld", b"\xff", OCTET_STREAM),
            ("module.mjs", b"export default 1;", "application/javascript"),
            ("module.mjs", b"\xff", OCTET_STREAM),
            ("logo.svg", b"<svg/>", "image/svg+xml"),
            ("logo.svg", b"\xff", OCTET_STREAM),
            // mime_guess maps .ts to an MPEG transport stream.
            ("code.ts", b"let x = 1;", PLAIN_TEXT),
            ("run.sh", b"echo hi", PLAIN_TEXT),
            ("shot.png", b"\x89PNG\r\n", "image/png"),
            ("notes", b"plain", PLAIN_TEXT),
            ("empty", b"", PLAIN_TEXT),
            ("blob", b"\xff\x00", OCTET_STREAM),
            ("blob.unknownext", b"\xff\x00", OCTET_STREAM),
        ] {
            let actual = selected(path, None, bytes);
            assert_eq!(actual, expected, "{path}");
        }
        for name in ["a.js", "a.xml", "a.yaml", "a.yml", "a.md", "a.css"] {
            let mime = selected(name, None, b"x");
            assert!(is_text_mime_type(&mime), "{name}: {mime}");
            assert_ne!(mime, PLAIN_TEXT, "{name} keeps its own type");
        }
    }

    #[test]
    fn a_valid_explicit_type_wins() {
        assert_eq!(
            selected("page.html", Some("text/markdown"), b"# hi"),
            "text/markdown"
        );
        assert_eq!(
            selected("page.html", Some("image/png"), b"<p>"),
            "image/png"
        );
        assert_eq!(
            selected("a", Some(" text/html; charset=utf-8 "), b"<p>"),
            "text/html; charset=utf-8"
        );
        assert_eq!(selected("a", Some("Text/HTML"), b"<p>"), "text/html");
    }

    #[test]
    fn unusable_explicit_types_are_rejected() {
        let long = format!("text/{}", "a".repeat(300));
        for value in [
            "",
            " ",
            "html",
            "text/",
            "/html",
            "text/;charset=utf-8",
            "text/*",
            "*/*",
            "text/html\r\nx: y",
            "text/plain;a=\";base64,\"",
            &long,
        ] {
            assert!(
                matches!(
                    select_mime_type(Path::new("a.html"), Some(value), b"x"),
                    Err(StoreFileError::InvalidMimeType(_))
                ),
                "{value:?}"
            );
        }
    }

    #[test]
    fn an_explicit_text_type_needs_utf8_bytes() {
        for value in [
            "text/html",
            "application/json",
            "application/ld+json",
            "image/svg+xml",
            "application/yaml",
            "application/javascript",
        ] {
            assert!(
                matches!(
                    select_mime_type(Path::new("a"), Some(value), NOT_UTF8),
                    Err(StoreFileError::NotUtf8(_))
                ),
                "{value}"
            );
        }
        assert_eq!(
            selected("a", Some("application/pdf"), NOT_UTF8),
            "application/pdf"
        );
    }

    #[test]
    fn the_digest_covers_the_data_url_and_not_the_raw_bytes() {
        let session = SessionRef::new(Some("coder".into()), "abc123".into()).unwrap();
        let url = media_url(&session, "text/html", b"<p>").unwrap();
        let CidUrl::Media { hash, .. } = &url else {
            panic!("not a media URL: {url}");
        };
        assert_eq!(
            *hash,
            harnx_core::crypto::sha256("data:text/html;base64,PHA+")
        );
        assert_ne!(*hash, harnx_core::crypto::sha256("<p>"));
        assert_eq!(url.session(), &session);
        assert_ne!(url, media_url(&session, "text/plain", b"<p>").unwrap());
    }
}
