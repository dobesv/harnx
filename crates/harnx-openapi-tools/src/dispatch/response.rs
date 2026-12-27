mod read;

use base64::{engine::general_purpose::STANDARD, Engine};
use harnx_http_auth::redact::SecretRedactor;
use reqwest::{
    header::{CONTENT_TYPE, LOCATION},
    Method, Response, StatusCode,
};
use serde_json::{Map, Value};
use url::Url;

use super::{
    error::{DispatchError, DispatchResult},
    headers::check_header_budget,
    limits::DispatchLimits,
    patches::{Envelope, ResultPatch},
};

const MAX_ERROR_DETAIL: usize = 1024;
const PATCHED_ERROR_DETAIL: &str =
    "upstream detail omitted because --tool-result-patch is configured";
const MAX_LOCATION_PATH_DECODE_LAYERS: usize = 4;
const RESPONSE_HEADERS: &[&str] = &[
    "content-type",
    "content-range",
    "location",
    "request-id",
    "x-request-id",
    "x-correlation-id",
    "x-arequestid",
    "atl-traceid",
    "x-amzn-requestid",
    "x-ms-request-id",
    "traceparent",
    "retry-after",
];

pub(super) async fn finish(
    mut response: Response,
    method: &Method,
    limits: DispatchLimits,
    redactor: &SecretRedactor,
    patch: ResultPatch<'_>,
) -> DispatchResult<Value> {
    let status = response.status();
    check_header_budget(response.headers()).map_err(|error| error.with_status(status))?;
    let encoding = media_encoding(&response);
    let bytes = read::read_body(&mut response, method, limits, encoding)
        .await
        .map_err(|error| error.with_status(status))?;
    let (body_encoding, body) = decode(&bytes, encoding, redactor);
    let headers = sanitized_headers(&response, redactor);
    if !status.is_success() && !status.is_redirection() {
        return Err(http_error(
            status,
            error_detail(body_encoding, &body, patch.configured()),
        ));
    }
    let envelope = Envelope {
        headers,
        body_encoding,
        body,
    };
    // Results too large for a reply are bounded by the output policy later.
    Ok(patch.apply(status, envelope, redactor)?.into_value(status))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Encoding {
    Json,
    Text,
    Binary,
}

fn media_encoding(response: &Response) -> Encoding {
    let mime = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<mime::Mime>().ok());
    match mime {
        Some(media)
            if media == mime::APPLICATION_JSON
                || media.subtype() == mime::JSON
                || media.suffix() == Some(mime::JSON) =>
        {
            Encoding::Json
        }
        Some(media) if media.type_() != mime::TEXT => Encoding::Binary,
        _ => Encoding::Text,
    }
}

// qual:allow(iosp) — select typed output without decoding or serializing unsanitized fallback bytes.
fn decode(bytes: &[u8], encoding: Encoding, redactor: &SecretRedactor) -> (&'static str, Value) {
    if bytes.is_empty() {
        return ("empty", Value::Null);
    }
    if encoding == Encoding::Json {
        if let Ok(mut json) = serde_json::from_slice::<Value>(bytes) {
            scrub_json(&mut json, redactor);
            return ("json", json);
        }
    }
    if encoding != Encoding::Binary {
        if let Ok(text) = std::str::from_utf8(bytes) {
            return ("text", Value::String(redactor.text(text).into_owned()));
        }
    }
    (
        "base64",
        Value::String(STANDARD.encode(redactor.bytes(bytes))),
    )
}

// qual:allow(iosp) — each JSON value kind selects an in-place scrub operation.
pub(super) fn scrub_json(value: &mut Value, redactor: &SecretRedactor) {
    match value {
        Value::String(text) => *text = redactor.text(text).into_owned(),
        Value::Array(array) => array.iter_mut().for_each(|v| scrub_json(v, redactor)),
        Value::Object(map) => scrub_object(map, redactor),
        _ => {
            let rendered = value.to_string();
            if redactor.text(&rendered) != rendered {
                *value = Value::String("[redacted]".into());
            }
        }
    }
}

// qual:allow(iosp) — retain ordinary fields first so redacted keys cannot overwrite them.
fn scrub_object(map: &mut Map<String, Value>, redactor: &SecretRedactor) {
    let mut renamed = Vec::new();
    for (key, mut child) in std::mem::take(map) {
        scrub_json(&mut child, redactor);
        match redactor.text(&key) {
            std::borrow::Cow::Borrowed(_) => {
                map.insert(key, child);
            }
            std::borrow::Cow::Owned(cleaned) => renamed.push((cleaned, child)),
        }
    }
    for (mut key, child) in renamed {
        if map.contains_key(&key) {
            // Never overwrite an ordinary response field with an echoed key.
            key = format!("{key}-{}", map.len());
            while map.contains_key(&key) {
                key.push('_');
            }
        }
        map.insert(key, child);
    }
}

fn sanitized_headers(response: &Response, redactor: &SecretRedactor) -> Map<String, Value> {
    RESPONSE_HEADERS
        .iter()
        .filter_map(|&name| {
            let header = response.headers().get(name)?;
            let text = if name == LOCATION {
                header
                    .to_str()
                    .ok()
                    .and_then(|value| safe_location(response.url(), value, redactor))
                    .unwrap_or_else(|| "[invalid location]".into())
            } else {
                header.to_str().ok()?.to_owned()
            };
            Some((
                name.to_string(),
                Value::String(redactor.text(&text).into_owned()),
            ))
        })
        .collect()
}

fn safe_location(base: &Url, value: &str, redactor: &SecretRedactor) -> Option<String> {
    if value.is_empty()
        || value
            .bytes()
            .any(|c| c.is_ascii_control() || matches!(c, b' ' | b'\\'))
    {
        return None;
    }
    let mut url = base.join(value).ok()?;
    if !matches!(url.scheme(), "http" | "https") || url.host().is_none() {
        return None;
    }
    url.set_username("").ok()?;
    url.set_password(None).ok()?;
    let mut decoded_path = url.path().as_bytes().to_vec();
    for layer in 0..=MAX_LOCATION_PATH_DECODE_LAYERS {
        if matches!(redactor.bytes(&decoded_path), std::borrow::Cow::Owned(_)) {
            return None;
        }
        // URI path decoding leaves '+' literal; stop at a fixed cap if escapes remain.
        let next_path = percent_encoding::percent_decode(&decoded_path).collect::<Vec<_>>();
        if next_path == decoded_path {
            break;
        }
        if layer == MAX_LOCATION_PATH_DECODE_LAYERS {
            return None;
        }
        decoded_path = next_path;
    }
    url.set_query(None);
    url.set_fragment(None);
    Some(url.into())
}

/// Upstream detail for an HTTP error message. Result patches don't run on
/// error bodies, so with any configured none of the body may be shown.
fn error_detail(encoding: &str, body: &Value, patched: bool) -> Option<String> {
    match encoding {
        "empty" => None,
        _ if patched => Some(PATCHED_ERROR_DETAIL.into()),
        "text" => body.as_str().map(str::to_owned),
        "json" => Some(body.to_string()),
        _ => Some("binary upstream body omitted".into()),
    }
}

fn http_error(status: StatusCode, detail: Option<String>) -> DispatchError {
    let mut message = format!("upstream returned HTTP {}", status.as_u16());
    if let Some(detail) = detail {
        message.push_str(": ");
        if detail.len() <= MAX_ERROR_DETAIL {
            message.push_str(&detail);
        } else {
            message.push_str("upstream detail omitted (above error detail byte limit)");
        }
    }
    DispatchError::http(status, message)
}
