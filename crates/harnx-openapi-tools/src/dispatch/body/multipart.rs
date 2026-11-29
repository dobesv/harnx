use serde_json::Value;

use super::{csv_field, decode, items, str_value, too_large, wire_body, BodySpec, WireBody};
use crate::dispatch::{
    error::{DispatchError, DispatchResult},
    limits::BODY_BYTES,
};

pub(super) fn multipart_body(
    media: &str,
    spec: &BodySpec,
    value: &Value,
) -> DispatchResult<WireBody> {
    let boundary = format!("harnx-{}", uuid::Uuid::new_v4().simple());
    let mut out = Vec::new();
    for part in parts(spec, value)? {
        part.append(&mut out, &boundary)?;
    }
    append(&mut out, format!("--{boundary}--\r\n").as_bytes())?;
    wire_body(&format!("{media}; boundary={boundary}"), out)
}

struct Part<'a> {
    name: &'a str,
    filename: Option<&'a str>,
    content_type: Option<&'a str>,
    bytes: Vec<u8>,
}

impl<'a> Part<'a> {
    fn parse(value: &'a Value) -> DispatchResult<Self> {
        let bytes = if let Some(encoded) = value["base64"].as_str() {
            decode(encoded)?
        } else {
            str_value(&value["text"])?.as_bytes().to_vec()
        };
        Ok(Self {
            name: str_value(&value["name"])?,
            filename: value["filename"].as_str(),
            content_type: value["content_type"].as_str(),
            bytes,
        })
    }

    fn append(self, out: &mut Vec<u8>, boundary: &str) -> DispatchResult<()> {
        let name = quoted(self.name)?;
        let mut headers =
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"");
        if let Some(file) = self.filename {
            if file.contains(['/', '\\']) {
                return Err(DispatchError::invalid(
                    "multipart filename must not contain path separators",
                ));
            }
            headers.push_str(&format!("; filename=\"{}\"", quoted(file)?));
        }
        headers.push_str("\r\n");
        append_type(&mut headers, self.content_type)?;
        append(out, headers.as_bytes())?;
        append(out, b"\r\n")?;
        append(out, &self.bytes)?;
        append(out, b"\r\n")
    }
}

// qual:allow(iosp) — Swagger CSV grouping updates the accumulated part and its bounded buffer together.
fn parts<'a>(spec: &BodySpec, value: &'a Value) -> DispatchResult<Vec<Part<'a>>> {
    let mut parts: Vec<Part<'a>> = Vec::new();
    for item in items(value)? {
        let part = Part::parse(item)?;
        if item["text"].is_string() && csv_field(spec, part.name) {
            if let Some(previous) = parts.iter_mut().find(|p| {
                p.name == part.name
                    && p.filename == part.filename
                    && p.content_type == part.content_type
            }) {
                append(&mut previous.bytes, b",")?;
                append(&mut previous.bytes, &part.bytes)?;
                continue;
            }
        }
        parts.push(part);
    }
    Ok(parts)
}

fn append_type(headers: &mut String, content_type: Option<&str>) -> DispatchResult<()> {
    if let Some(media) = content_type {
        let parsed = media
            .parse::<mime::Mime>()
            .map_err(|_| DispatchError::invalid("invalid multipart part content_type"))?;
        if media.chars().any(char::is_control)
            || parsed.type_() == mime::STAR
            || parsed.subtype() == mime::STAR
        {
            return Err(DispatchError::invalid(
                "multipart part requires a concrete content_type",
            ));
        }
        headers.push_str(&format!("Content-Type: {media}\r\n"));
    }
    Ok(())
}

fn quoted(text: &str) -> DispatchResult<String> {
    if text.is_empty() || text.chars().any(char::is_control) {
        return Err(DispatchError::invalid(
            "multipart names and filenames must be nonempty and contain no control characters",
        ));
    }
    Ok(text.replace('\\', "\\\\").replace('"', "\\\""))
}

fn append(out: &mut Vec<u8>, bytes: &[u8]) -> DispatchResult<()> {
    if bytes.len() > BODY_BYTES.saturating_sub(out.len()) {
        return Err(too_large());
    }
    out.extend_from_slice(bytes);
    Ok(())
}
