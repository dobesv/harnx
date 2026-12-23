//! What native mode and shared NATS mode forward of an upstream MRTR
//! challenge. Client-credentials mode doesn't come here: it withholds every
//! challenge.
//!
//! The challenge reaches the session transcript and the journal, and in
//! shared mode every NATS caller, so the credentials in use must not appear
//! in it. Only text shown to the user is rewritten: the message, the
//! summary and an A2UI surface's display strings. Rewriting anything else
//! would change what the challenge does (a link's target, a component id, a
//! data binding path, a data-model default or action context that is
//! submitted back), so a credential there withholds the whole challenge
//! instead.
//!
//! `key` and `request_state` are a documented exception: they are routing
//! data the upstream reads back on the rerun, so they are forwarded as the
//! upstream wrote them. They reach the caller and the journal unredacted;
//! upstreams should keep them opaque.

use harnx_toolset::{ToolInputRequired, ToolInvokeError};
use serde_json::Value;

use crate::native::toolset::json_redaction::has_secret;

/// What the caller sees instead of a challenge that quotes a configured
/// credential in a link or in a surface's structure.
pub(crate) const WITHHELD_CREDENTIAL_CHALLENGE: &str =
    "the remote MCP server asked for input that quotes a configured credential in a link or form \
     structure, so harnx did not present it";

/// A2UI string properties that hold text shown to the user. They are
/// redacted in place, outside the [`SUBMITTED_SUBTREES`].
const DISPLAY_TEXT_KEYS: [&str; 6] = [
    "text",
    "label",
    "placeholder",
    "message",
    "description",
    "userMessage",
];

/// A2UI properties whose whole subtree is data sent back to the upstream:
/// `createSurface.dataModel` and an action event's `context`. A `label` or
/// `text` there is a value, not display text, so nothing in them is
/// rewritten and a credential anywhere inside withholds the challenge.
const SUBMITTED_SUBTREES: [&str; 2] = ["dataModel", "context"];

/// How many rounds of decoding a `url` is checked through, so a
/// double- or triple-encoded credential is still found. A link that would
/// still decode differently after this many rounds is withheld.
const URL_DECODE_ROUNDS: usize = 3;

/// The challenge with credentials redacted from its display text, or a
/// recoverable error when a credential sits where it can't be rewritten.
pub(crate) fn forward(
    challenge: Box<ToolInputRequired>,
    auth: &dyn crate::UpstreamAuth,
) -> ToolInvokeError {
    sanitize(*challenge, auth).map_or_else(
        || ToolInvokeError::Recoverable(WITHHELD_CREDENTIAL_CHALLENGE.into()),
        |challenge| ToolInvokeError::InputRequired(Box::new(challenge)),
    )
}

/// `None` withholds the challenge. A `url` challenge whose link contains a
/// credential is withheld, since a redacted link no longer works.
fn sanitize(
    challenge: ToolInputRequired,
    auth: &dyn crate::UpstreamAuth,
) -> Option<ToolInputRequired> {
    // Exhaustive, so a new challenge field needs a decision here.
    let ToolInputRequired {
        key,
        kind,
        message,
        surface,
        url,
        summary,
        request_state,
    } = challenge;
    if url.as_deref().is_some_and(|url| url_has_secret(auth, url)) {
        return None;
    }
    let surface = match surface {
        Some(surface) => Some(sanitize_surface(surface, auth)?),
        None => None,
    };
    Some(ToolInputRequired {
        key,
        kind,
        message: message.map(|message| auth.redact(&message).into_owned()),
        surface,
        url,
        summary: auth.redact(&summary).into_owned(),
        request_state,
    })
}

/// Whether `url` contains a credential, literally or encoded. Two decode
/// chains are followed: plain percent-decoding, and form decoding (`+` read
/// as a space, then percent-decoding), since `a+b%2Bc` only spells `a b+c`
/// when `+` is replaced before the `%2B` is decoded. Fails closed: a link
/// still carrying escapes after [`URL_DECODE_ROUNDS`] counts as a secret.
fn url_has_secret(auth: &dyn crate::UpstreamAuth, url: &str) -> bool {
    decode_chain_has_secret(auth, url, percent_decode)
        || decode_chain_has_secret(auth, url, |text| percent_decode(&text.replace('+', " ")))
}

fn percent_decode(text: &str) -> String {
    percent_encoding::percent_decode_str(text)
        .decode_utf8_lossy()
        .into_owned()
}

fn decode_chain_has_secret(
    auth: &dyn crate::UpstreamAuth,
    url: &str,
    decode: impl Fn(&str) -> String,
) -> bool {
    let candidate_has_secret =
        |text: &str| has_secret(auth, text) || has_secret(auth, &text.replace('+', " "));
    let mut text = url.to_owned();
    for _ in 0..URL_DECODE_ROUNDS {
        if candidate_has_secret(&text) {
            return true;
        }
        let decoded = decode(&text);
        if decoded == text {
            return false;
        }
        text = decoded;
    }
    candidate_has_secret(&text) || percent_decode(&text) != text
}

/// Redact display strings in an A2UI surface, or `None` when a credential
/// appears in any other string or in a property name. Those carry the
/// surface's structure (component ids and kinds, binding paths, event
/// names) or data submitted back ([`SUBMITTED_SUBTREES`]), and rewriting
/// them would break the form or change the answer.
/// Configured credentials are expected to be long, opaque values; a short
/// `--header` value that happens to occur in a catalog name (`ie` in
/// `TextField`) withholds the challenge rather than corrupting it.
fn sanitize_surface(mut surface: Value, auth: &dyn crate::UpstreamAuth) -> Option<Value> {
    let mut scan = SurfaceScan {
        auth,
        structural: false,
    };
    scan.walk(&mut surface);
    (!scan.structural).then_some(surface)
}

struct SurfaceScan<'a> {
    auth: &'a dyn crate::UpstreamAuth,
    /// A credential outside display text.
    structural: bool,
}

impl SurfaceScan<'_> {
    fn walk(&mut self, value: &mut Value) {
        match value {
            Value::String(text) => self.structural |= has_secret(self.auth, text),
            Value::Array(items) => items.iter_mut().for_each(|item| self.walk(item)),
            Value::Object(map) => map
                .iter_mut()
                .for_each(|(key, item)| self.property(key, item)),
            _ => {}
        }
    }

    fn property(&mut self, key: &str, value: &mut Value) {
        self.structural |= has_secret(self.auth, key);
        match value {
            _ if SUBMITTED_SUBTREES.contains(&key) => {
                self.structural |= contains_secret(self.auth, value);
            }
            Value::String(text) if DISPLAY_TEXT_KEYS.contains(&key) => {
                *text = self.auth.redact(text).into_owned();
            }
            _ => self.walk(value),
        }
    }
}

/// Whether any string or property name in `value` contains a credential.
fn contains_secret(auth: &dyn crate::UpstreamAuth, value: &Value) -> bool {
    match value {
        Value::String(text) => has_secret(auth, text),
        Value::Array(items) => items.iter().any(|item| contains_secret(auth, item)),
        Value::Object(map) => map
            .iter()
            .any(|(key, item)| has_secret(auth, key) || contains_secret(auth, item)),
        _ => false,
    }
}

#[cfg(test)]
mod tests;
