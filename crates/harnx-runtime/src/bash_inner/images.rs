//! Per-run registry of images inner calls returned to the script.
//!
//! A `bash` run forwards an image to the model only when one of these marker
//! lines reaches its final stdout. Candidates come from the inner outcome the
//! script actually received (after `classify_output`), never from nested
//! values, JSON mirrors or output the classification discarded.

use std::collections::HashMap;

use harnx_core::cid_url::CidUrl;
use harnx_script::commands::{is_assistant_visible, media_block_marker};
use serde_json::Value;

use super::media::{stored_marker, BlockSlot, StoredBlock};
use super::InnerOutcome;

/// Most image candidates one run records. Later candidates aren't registered,
/// so their markers can't be forwarded.
pub const MAX_IMAGE_CANDIDATES: usize = 256;

/// Where a candidate's bytes are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageSource {
    /// This run's media store wrote the bytes; CID, MIME and size are trusted.
    Stored,
    /// A `cid:media:` link a tool returned unchanged. Its MIME and size are
    /// the link's claims, and the blob may be missing or hashed differently.
    PassThrough,
}

/// One image an inner call returned to the script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageCandidate {
    /// The `cid:media:` URL as the script saw it.
    pub source_cid: String,
    pub mime: String,
    /// Decoded bytes for stored images; the link's `size` claim, if any, for
    /// pass-through links.
    pub size: Option<u64>,
    pub source: ImageSource,
}

/// Image candidates for one run, keyed by the exact marker line the script
/// sees for each.
#[derive(Debug, Clone, Default)]
pub struct ImageCandidates {
    by_marker: HashMap<String, ImageCandidate>,
}

impl ImageCandidates {
    /// The candidate whose marker is exactly `marker_line` (no newline).
    pub fn get(&self, marker_line: &str) -> Option<&ImageCandidate> {
        self.by_marker.get(marker_line)
    }

    pub fn len(&self) -> usize {
        self.by_marker.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_marker.is_empty()
    }

    /// First registration of a marker wins; the same marker always names
    /// the same CID and MIME, so a repeat adds nothing.
    pub(crate) fn register(&mut self, marker: String, candidate: ImageCandidate) {
        if self.by_marker.len() < MAX_IMAGE_CANDIDATES {
            self.by_marker.entry(marker).or_insert(candidate);
        }
    }

    pub(crate) fn register_all(&mut self, found: Vec<(String, ImageCandidate)>) {
        for (marker, candidate) in found {
            self.register(marker, candidate);
        }
    }
}

/// Image candidates in the blocks `outcome` hands to the script: the content
/// of a successful result, or of a recoverable error's `partial_result`.
/// `stored` names the blocks this run's media store produced.
pub(super) fn returned_images(
    outcome: &InnerOutcome,
    stored: &[StoredBlock],
) -> Vec<(String, ImageCandidate)> {
    let (returned, partial) = match outcome {
        InnerOutcome::Ok { result } => (&result.output, false),
        InnerOutcome::ToolError {
            partial_result: Some(partial_result),
            ..
        } => (partial_result, true),
        _ => return Vec::new(),
    };
    let Some(blocks) = returned.get("content").and_then(Value::as_array) else {
        return Vec::new();
    };
    blocks
        .iter()
        .enumerate()
        .filter(|(_, block)| is_assistant_visible(block))
        .filter_map(|(index, block)| {
            let slot = BlockSlot { partial, index };
            match stored.iter().find(|stored| stored.slot == slot) {
                Some(stored) => stored_image(block, stored),
                // Text that looks like a stored block but wasn't written by
                // this run's store is ordinary text, never a candidate.
                None => pass_through_image(block),
            }
        })
        .collect()
}

fn stored_image(block: &Value, stored: &StoredBlock) -> Option<(String, ImageCandidate)> {
    let attachment = &stored.attachment;
    if !is_image_mime(&attachment.mime_type) {
        return None;
    }
    let marker = stored_marker(attachment).ok()?;
    // The block is what the script renders; record it only if it is still
    // the marker this run wrote.
    if block.get("text").and_then(Value::as_str) != Some(marker.as_str()) {
        return None;
    }
    Some((
        marker,
        ImageCandidate {
            source_cid: attachment.cid.clone(),
            mime: attachment.mime_type.clone(),
            size: Some(attachment.size as u64),
            source: ImageSource::Stored,
        },
    ))
}

fn pass_through_image(block: &Value) -> Option<(String, ImageCandidate)> {
    let (uri, mime) = media_link_fields(block)?;
    CidUrl::parse(uri).ok()?;
    is_image_mime(mime).then_some(())?;
    let marker = media_block_marker(block)?;
    Some((
        marker,
        ImageCandidate {
            source_cid: uri.to_owned(),
            mime: mime.to_owned(),
            size: block.get("size").and_then(Value::as_u64),
            source: ImageSource::PassThrough,
        },
    ))
}

/// `uri` and `mimeType` of a `resource_link` to a `cid:media:` URL.
fn media_link_fields(block: &Value) -> Option<(&str, &str)> {
    if block.get("type").and_then(Value::as_str) != Some("resource_link") {
        return None;
    }
    let uri = block.get("uri").and_then(Value::as_str)?;
    if !uri.starts_with("cid:media:") {
        return None;
    }
    Some((uri, block.get("mimeType").and_then(Value::as_str)?))
}

/// The engine's test for a tool-result image MIME type
/// (`harnx_engine::media`): `image/*`, parameters ignored.
pub(crate) fn is_image_mime(mime: &str) -> bool {
    mime.split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
        .starts_with("image/")
}

#[cfg(test)]
mod tests;
