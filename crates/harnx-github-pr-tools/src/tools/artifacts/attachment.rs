// SPDX-License-Identifier: MIT OR Apache-2.0

//! `read_pull_request_artifact_attachment`: download one of an artifact's attachment
//! URLs into the calling session's attachments. Images come back as a `resource_link`
//! the engine shows the model; videos and SVG come back as a plain `cid_url`.

use super::{artifact_not_found, attachment_urls, body_of, get_artifact, web_origin};
use crate::tools::{
    download::{download, DownloadError, Downloaded, MAX_ATTACHMENT_BYTES},
    fail,
    specs::AttachmentArgs,
    Caller, ToolDeps, ToolResult,
};
use harnx_blob_store::media::{put_media_with_chunk_limit, MediaBlob};
use harnx_core::{
    attachments::cid_for_data_url_with_session,
    cid_url::{CidUrl, SessionRef},
    crypto::base64_encode,
};
use harnx_toolset::ToolInvokeError;
use serde_json::{json, Value};
use url::Url;

/// Images the model is shown.
const SHOWN: [&str; 4] = ["image/png", "image/jpeg", "image/gif", "image/webp"];
/// Files stored and returned as a `cid_url` only. SVG is an image type the model must not
/// be handed as one: it can carry script and isn't a raster.
const STORED: [&str; 4] = [
    "video/mp4",
    "video/quicktime",
    "video/webm",
    "image/svg+xml",
];

/// How a downloaded type is returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Delivery {
    Image,
    Link,
}

fn delivery(mime_type: &str) -> Result<Delivery, ToolInvokeError> {
    if SHOWN.contains(&mime_type) {
        return Ok(Delivery::Image);
    }
    if STORED.contains(&mime_type) {
        return Ok(Delivery::Link);
    }
    Err(fail(format!(
        "attachment_unsupported_type: the attachment is {mime_type}; only PNG, JPEG, GIF, \
         WebP, MP4, QuickTime, WebM and SVG files can be read"
    )))
}

fn download_error(error: DownloadError) -> ToolInvokeError {
    match error {
        DownloadError::TooLarge { .. } => fail(format!("attachment_too_large: {error}")),
        DownloadError::Status {
            status: status @ (401 | 403 | 404),
        } => fail(format!(
            "attachment_unavailable: GitHub answered HTTP {status} for the attachment; \
             attachments of private repositories may not accept the configured credentials"
        )),
        other => fail(format!("attachment_unavailable: {other}")),
    }
}

fn caller_session(caller: &Caller) -> Result<SessionRef, ToolInvokeError> {
    SessionRef::new(caller.agent.clone(), caller.session_id.clone())
        .map_err(|error| fail(format!("session_unattested: {error}")))
}

/// The `cid:media:` URL of `bytes` stored as `mime_type`, owned by `session`. Like every
/// attachment producer it hashes the `data:<mime>;base64,<bytes>` URL, which worker
/// hydration recomputes from the stored blob, not the raw bytes.
pub(crate) fn media_url(
    session: &SessionRef,
    mime_type: &str,
    bytes: &[u8],
) -> Result<CidUrl, ToolInvokeError> {
    let data_url = format!("data:{mime_type};base64,{}", base64_encode(bytes));
    CidUrl::parse(&cid_for_data_url_with_session(session, &data_url))
        .map_err(|error| fail(format!("attachment_unavailable: no media URL: {error}")))
}

/// The tool result for a stored file.
fn delivered(details: Value, url: &CidUrl, file: &Downloaded, how: Delivery) -> Value {
    if how == Delivery::Link {
        return details;
    }
    let extension = file.mime_type.trim_start_matches("image/");
    json!({"content": [
        {"type": "text", "text": details.to_string()},
        {
            "type": "resource_link",
            "uri": url.to_string(),
            "name": format!("attachment.{extension}"),
            "mimeType": file.mime_type,
            "size": file.bytes.len(),
        },
    ]})
}

impl ToolDeps {
    pub(in crate::tools) async fn read_attachment(
        &self,
        caller: &Caller,
        args: AttachmentArgs,
    ) -> ToolResult {
        let origin = web_origin(&self.web)?;
        let requested = Url::parse(&args.url)
            .map_err(|error| fail(format!("invalid_request: url is not a URL: {error}")))?;
        let target = self.target(&args, None).await?;
        let (pr, number) = (&target.pr, args.artifact_number);
        let (artifact, token) = self
            .read(&target, |api| async move {
                let artifact = get_artifact(&api, pr, number).await?;
                Ok((artifact, api.token().to_owned()))
            })
            .await?;
        let artifact = artifact.ok_or_else(|| artifact_not_found(pr, number))?;
        // Only a URL the artifact itself links, on the web origin, is fetched.
        if !attachment_urls(body_of(&artifact), Some(origin)).contains(&requested.to_string()) {
            return Err(fail(format!(
                "attachment_not_in_artifact: {requested} is not one of artifact {number}'s \
                 attachment_urls on {origin}; get_pull_request_artifact lists them"
            )));
        }
        let file = download(&*self.web.transport, requested.clone(), origin, &token)
            .await
            .map_err(download_error)?;
        let how = delivery(&file.mime_type)?;
        let session = caller_session(caller)?;
        let url = media_url(&session, &file.mime_type, &file.bytes)?;
        let bucket = self
            .web
            .bucket(&self.jetstream)
            .await
            .map_err(|error| fail(format!("attachment_store_unavailable: {error:#}")))?;
        let blob = MediaBlob {
            url: &url,
            bytes: &file.bytes,
            mime_type: &file.mime_type,
        };
        // A valid broker ceiling can be below async-nats' default chunk size.
        let max_chunk_bytes = self.jetstream.client().server_info().max_payload;
        put_media_with_chunk_limit(bucket, blob, max_chunk_bytes)
            .await
            .map_err(|error| fail(format!("attachment_store_unavailable: {error:#}")))?;
        // Renew the session's retention clock, as other session-media writers do.
        let _ = harnx_blob_store::touch_activity(&self.jetstream, &session.owner()).await;
        let details = json!({
            "pull_request": pr.label(),
            "artifact_number": number,
            "url": requested.as_str(),
            "cid_url": url.to_string(),
            "mime_type": file.mime_type,
            "size": file.bytes.len(),
            "max_size": MAX_ATTACHMENT_BYTES,
        });
        Ok(delivered(details, &url, &file, how))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deliveries_by_type() {
        assert_eq!(delivery("image/png").unwrap(), Delivery::Image);
        assert_eq!(delivery("image/svg+xml").unwrap(), Delivery::Link);
        assert_eq!(delivery("video/mp4").unwrap(), Delivery::Link);
        let Err(ToolInvokeError::Recoverable(message)) = delivery("application/zip") else {
            panic!("zip is refused");
        };
        assert!(
            message.starts_with("attachment_unsupported_type:"),
            "{message}"
        );
    }
}
