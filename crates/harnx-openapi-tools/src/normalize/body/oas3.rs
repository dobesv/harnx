//! OpenAPI 3.x request-body resolution and media-branch construction.

use std::collections::BTreeMap;

use serde_json::{json, Map, Value};

use crate::compact::SchemaCompactor;
use crate::document::SpecDocument;
use crate::envelope::BodyInput;
use crate::error::{SpecError, SpecResult};
use crate::media::MediaBranch;

use super::{check_media_key, BodySpec};

pub(super) fn build_body(
    document: &SpecDocument,
    operation: &Map<String, Value>,
    context: &str,
    compactor: &mut SchemaCompactor<'_>,
) -> SpecResult<Option<BodySpec>> {
    let Some(raw_body) = operation.get("requestBody") else {
        return Ok(None);
    };
    let request_body = resolve_request_body(document, raw_body, context, compactor)?;
    let required = request_body.get("required") == Some(&Value::Bool(true));
    let branches = build_branches(request_body, context, compactor)?;
    Ok(Some(BodySpec {
        required,
        branches,
        input: BodyInput::Direct(Value::Null),
        form_fields: Vec::new(),
    }))
}

/// Resolve an operation's `requestBody`, following an enclosing
/// `#/components/requestBodies/…` reference.
///
/// The resolved component is borrowed, never deep-cloned, and following the
/// reference reserves the shared budget for every `content` entry's retained
/// copies (branch schema, body input, assembled operation input; wildcards
/// reserve both envelope variants) before any of those copies exist — so a
/// shared component with a large inline schema cannot fan out across
/// operations uncharged.
fn resolve_request_body<'a>(
    document: &'a SpecDocument,
    request_body: &'a Value,
    context: &str,
    compactor: &mut SchemaCompactor<'_>,
) -> SpecResult<&'a Value> {
    let Some(reference) = request_body.get("$ref").and_then(Value::as_str) else {
        return Ok(request_body);
    };
    let resolved = crate::refs::resolve_pointer(&document.root, reference, context)?;
    compactor.charge_request_body_copies(resolved, reference)?;
    Ok(resolved)
}

fn build_branches<'a>(
    request_body: &'a Value,
    context: &str,
    compactor: &mut SchemaCompactor<'_>,
) -> SpecResult<Vec<MediaBranch>> {
    let content = request_content(request_body, context)?;
    let mut advertised: BTreeMap<String, &'a str> = BTreeMap::new();
    content
        .iter()
        .map(|(media_type, entry)| {
            build_branch(media_type, entry, context, compactor, &mut advertised)
        })
        .collect()
}

fn request_content<'a>(
    request_body: &'a Value,
    context: &str,
) -> SpecResult<&'a Map<String, Value>> {
    let Some(content) = request_body.get("content").and_then(Value::as_object) else {
        return Err(SpecError::invalid(
            context,
            "request body without a `content` map",
        ));
    };
    if content.is_empty() {
        return Err(SpecError::invalid(
            context,
            "request body advertises no media entries",
        ));
    }
    Ok(content)
}

fn build_branch<'a>(
    media_type: &'a str,
    entry: &Value,
    context: &str,
    compactor: &mut SchemaCompactor<'_>,
    advertised: &mut BTreeMap<String, &'a str>,
) -> SpecResult<MediaBranch> {
    validate_media_entry(media_type, entry, context)?;
    let schema = compactor.compact(entry.get("schema").unwrap_or(&json!({})))?;
    let encoding = entry
        .get("encoding")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let branch = MediaBranch::new(media_type, schema, encoding, context)?;
    check_media_key(advertised, media_type, &branch, context)?;
    Ok(branch)
}

fn validate_media_entry(media_type: &str, entry: &Value, context: &str) -> SpecResult<()> {
    if !entry.is_object() {
        return Err(SpecError::invalid(
            context,
            format!("request media {media_type:?} must be an object"),
        ));
    }
    if entry.get("$ref").is_some() {
        return Err(SpecError::unsupported(
            context,
            format!(
            "request media {media_type:?} uses unsupported `$ref`; inline the media type object"
        ),
        ));
    }
    for key in ["itemSchema", "prefixEncoding", "itemEncoding"] {
        if entry.get(key).is_some() {
            return Err(SpecError::unsupported(context, format!(
                "request media {media_type:?} uses unsupported `{key}`; streaming and positional request encoding are not supported"
            )));
        }
    }
    Ok(())
}
