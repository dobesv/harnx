use std::collections::HashMap;

use base64::{engine::general_purpose::STANDARD, Engine};
use reqwest::{
    header::{HeaderValue, CONTENT_TYPE},
    Request,
};
use serde_json::Value;
use url::form_urlencoded::Serializer;

use crate::{
    envelope::BodyInput,
    media::{select_media_branch, MediaKind},
    normalize::{BodySpec, NormalizedOperation, ParamStyle},
};

use super::{
    error::{DispatchError, DispatchResult},
    limits::BODY_BYTES,
};

mod multipart;

pub(super) fn set_body(
    request: &mut Request,
    op: &NormalizedOperation,
    args: &Value,
) -> DispatchResult<()> {
    if let (Some(spec), Some(input)) = (&op.body, args.get("body")) {
        let body = encode_body(spec, input)?;
        let content_type = HeaderValue::from_str(&body.content_type)
            .map_err(|_| DispatchError::invalid("invalid body content type"))?;
        request.headers_mut().insert(CONTENT_TYPE, content_type);
        *request.body_mut() = Some(body.bytes.into());
    }
    Ok(())
}

struct WireBody {
    content_type: String,
    bytes: Vec<u8>,
}

fn encode_body(spec: &BodySpec, input: &Value) -> DispatchResult<WireBody> {
    if matches!(spec.input, BodyInput::Direct(_)) {
        let branch = spec
            .branches
            .first()
            .ok_or_else(|| DispatchError::invalid("no encoder for body"))?;
        return json_bytes(&branch.media_type, input);
    }
    let media = str_value(&input["content_type"])?;
    let kind = select_media_branch(&spec.branches, media)
        .and_then(|b| b.payload_kind(media))
        .filter(|kind| kind.encoding() == input["encoding"].as_str())
        .ok_or_else(|| {
            DispatchError::invalid(
                "body content_type and encoding must match an advertised media branch",
            )
        })?;
    match kind {
        MediaKind::Json | MediaKind::JsonPatch => json_bytes(media, &input["value"]),
        MediaKind::Text => wire_body(media, str_value(&input["text"])?.as_bytes().to_vec()),
        MediaKind::UrlencodedForm => form_body(media, spec, &input["fields"]),
        MediaKind::Multipart => multipart::multipart_body(media, spec, &input["parts"]),
        MediaKind::Base64 => wire_body(media, decode(str_value(&input["base64"])?)?),
        MediaKind::Wildcard => Err(DispatchError::invalid(
            "body requires a concrete media type",
        )),
    }
}

fn json_bytes(media: &str, input: &Value) -> DispatchResult<WireBody> {
    let bytes = serde_json::to_vec(input)
        .map_err(|_| DispatchError::invalid("body is not serializable JSON"))?;
    wire_body(media, bytes)
}

fn wire_body(media: &str, bytes: Vec<u8>) -> DispatchResult<WireBody> {
    if bytes.len() > BODY_BYTES {
        return Err(too_large());
    }
    Ok(WireBody {
        content_type: media.to_owned(),
        bytes,
    })
}

fn form_body(media: &str, spec: &BodySpec, fields: &Value) -> DispatchResult<WireBody> {
    let entries = items(fields)?
        .iter()
        .map(|field| {
            Ok((
                str_value(&field["name"])?,
                str_value(&field["value"])?.to_owned(),
            ))
        })
        .collect::<DispatchResult<Vec<_>>>()?;
    let fields = collapse_csv(spec, entries);
    let mut encoded = Serializer::new(String::new());
    encoded.extend_pairs(fields);
    wire_body(media, encoded.finish().into_bytes())
}

fn csv_field(spec: &BodySpec, name: &str) -> bool {
    spec.form_fields.iter().any(|field| {
        field.name == name && field.collection_format == ParamStyle::Form { explode: false }
    })
}

fn collapse_csv<'a>(spec: &BodySpec, entries: Vec<(&'a str, String)>) -> Vec<(&'a str, String)> {
    let mut fields: Vec<(&str, String)> = Vec::new();
    let mut first: HashMap<&str, usize> = HashMap::new();
    for (name, value) in entries {
        if csv_field(spec, name) {
            let index = *first.entry(name).or_insert(fields.len());
            if let Some((_, previous)) = fields.get_mut(index) {
                previous.push(',');
                previous.push_str(&value);
                continue;
            }
        }
        fields.push((name, value));
    }
    fields
}

fn items(value: &Value) -> DispatchResult<&Vec<Value>> {
    value
        .as_array()
        .ok_or_else(|| DispatchError::invalid("body payload must be an array"))
}

fn str_value(value: &Value) -> DispatchResult<&str> {
    value
        .as_str()
        .ok_or_else(|| DispatchError::invalid("body payload must be a string"))
}

fn decode(encoded: &str) -> DispatchResult<Vec<u8>> {
    if encoded.len() > base64::encoded_len(BODY_BYTES, true).unwrap_or(BODY_BYTES) {
        return Err(too_large());
    }
    STANDARD
        .decode(encoded)
        .map_err(|_| DispatchError::invalid("expected standard padded base64 bytes"))
}

fn too_large() -> DispatchError {
    DispatchError::limit("HTTP request body exceeds the inline upload budget")
}
