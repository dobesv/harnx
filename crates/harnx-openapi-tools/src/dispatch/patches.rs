//! Operator jaq patches on decoded responses (`--tool-result-patch`), and the
//! compiling and error wording they share with `--tool-call-patch`
//! (`call_patches.rs`).
//!
//! Result patches see the operation's raw tool name and the redacted envelope,
//! before size limits, previews and retention. Only the body can be rewritten
//! and only headers can be dropped, so the header allowlist and the sanitized
//! `location` stay in force without a second check.

use harnx_http_auth::redact::SecretRedactor;
use harnx_jaq_patch::{DocumentFailure, PatchError, PatchLimits, PatchPipeline, StageFailure};
use reqwest::StatusCode;
use serde_json::{json, Map, Value};

use super::{
    error::{DispatchConfigError, DispatchError, DispatchResult},
    response::scrub_json,
};

const RESULT_FLAG: &str = "--tool-result-patch";

/// The compiled result patches of one server.
pub(super) struct ResultPatches(PatchPipeline);

/// Compile one flag's expressions with the limits every per-call patch shares.
pub(super) fn compile_pipeline(
    flag: &'static str,
    expressions: &[String],
) -> Result<PatchPipeline, DispatchConfigError> {
    PatchPipeline::compile(flag, expressions, PatchLimits::default())
        .map_err(|error| DispatchConfigError::tool_patch(error.to_string()))
}

impl ResultPatches {
    pub(super) fn compile(expressions: &[String]) -> Result<Self, DispatchConfigError> {
        compile_pipeline(RESULT_FLAG, expressions).map(Self)
    }

    /// These patches bound to one call's raw tool name.
    pub(super) fn for_tool<'a>(&'a self, tool: &'a str) -> ResultPatch<'a> {
        ResultPatch {
            tool,
            pipeline: &self.0,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct ResultPatch<'a> {
    tool: &'a str,
    pipeline: &'a PatchPipeline,
}

/// A decoded, redacted response as the agent sees it.
pub(super) struct Envelope {
    pub(super) headers: Map<String, Value>,
    pub(super) body_encoding: &'static str,
    pub(super) body: Value,
}

impl Envelope {
    pub(super) fn into_value(self, status: StatusCode) -> Value {
        json!({
            "status": status.as_u16(),
            "headers": self.headers,
            "body_encoding": self.body_encoding,
            "body": self.body,
        })
    }
}

/// Why a patch's result was withheld. The text reaches agents and logs, so no
/// variant may carry response data.
#[derive(Debug, thiserror::Error)]
enum ResultPatchFailure {
    #[error("{0}")]
    Stage(String),
    #[error("--tool-result-patch returned a value that isn't an object with status, headers, body_encoding and body")]
    Shape,
    #[error("--tool-result-patch returned an unexpected top-level key")]
    ExtraKey,
    #[error("--tool-result-patch changed the operation name")]
    Name,
    #[error("--tool-result-patch changed the HTTP status")]
    Status,
    #[error("--tool-result-patch added or changed a response header")]
    Headers,
    #[error("--tool-result-patch changed the body without returning json, or text with a string")]
    Body,
}

/// A stage failure without the measured size or depth, which the shared
/// crate's own message includes. Here those numbers describe a response the
/// caller isn't allowed to see, or arguments that don't belong in a log.
pub(super) fn describe_stage(error: &PatchError) -> String {
    let PatchError {
        flag,
        index,
        total,
        failure,
    } = error;
    let failure = match failure {
        StageFailure::Input(failure) => format!("input {}", describe_document(failure)),
        StageFailure::Output(failure) => format!("output {}", describe_document(failure)),
        StageFailure::Run(failure) => failure.to_string(),
    };
    format!("{flag} patch {index} of {total} {failure}")
}

fn describe_document(failure: &DocumentFailure) -> String {
    match failure {
        DocumentFailure::NotSerializable => failure.to_string(),
        DocumentFailure::TooLarge { limit, .. } => {
            format!("exceeds the per-stage document size limit ({limit} bytes)")
        }
        DocumentFailure::TooDeep { limit, .. } => {
            format!("exceeds the per-stage document depth limit ({limit})")
        }
    }
}

impl ResultPatch<'_> {
    /// Whether any result patch is configured. If so, HTTP error bodies are
    /// withheld for every operation, because patches don't run on them.
    pub(super) fn configured(self) -> bool {
        !self.pipeline.is_empty()
    }

    pub(super) fn apply(
        self,
        status: StatusCode,
        original: Envelope,
        redactor: &SecretRedactor,
    ) -> DispatchResult<Envelope> {
        if !self.configured() {
            return Ok(original);
        }
        self.rewrite(status, original, redactor)
            .map_err(|failure| DispatchError::patch(status, &failure.to_string()))
    }

    fn rewrite(
        self,
        status: StatusCode,
        original: Envelope,
        redactor: &SecretRedactor,
    ) -> Result<Envelope, ResultPatchFailure> {
        let input = json!({
            "name": self.tool,
            "status": status.as_u16(),
            "headers": original.headers,
            "body_encoding": original.body_encoding,
            "body": original.body,
        });
        let output = self
            .pipeline
            .apply(input)
            .map_err(|error| ResultPatchFailure::Stage(describe_stage(&error)))?;
        let output = PatchedFields::take(output, self.tool)?;
        if output.status != json!(status.as_u16()) {
            return Err(ResultPatchFailure::Status);
        }
        let headers = retained_headers(output.headers, &original.headers)?;
        let (body_encoding, body) =
            if output.body_encoding == original.body_encoding && output.body == original.body {
                // Already redacted. A second pass could alter it, because the
                // replacement marker can itself contain a configured secret.
                (original.body_encoding, original.body)
            } else {
                changed_body(&output.body_encoding, output.body, redactor)?
            };
        Ok(Envelope {
            headers,
            body_encoding,
            body,
        })
    }
}

/// The four required fields of a patch's output, still unchecked.
struct PatchedFields {
    status: Value,
    headers: Value,
    body_encoding: Value,
    body: Value,
}

impl PatchedFields {
    fn take(output: Value, tool: &str) -> Result<Self, ResultPatchFailure> {
        let Value::Object(mut fields) = output else {
            return Err(ResultPatchFailure::Shape);
        };
        if fields.remove("name").is_some_and(|name| name != tool) {
            return Err(ResultPatchFailure::Name);
        }
        let mut required = |key| fields.remove(key).ok_or(ResultPatchFailure::Shape);
        let taken = Self {
            status: required("status")?,
            headers: required("headers")?,
            body_encoding: required("body_encoding")?,
            body: required("body")?,
        };
        if !fields.is_empty() {
            return Err(ResultPatchFailure::ExtraKey);
        }
        Ok(taken)
    }
}

/// `patched`, if every entry is one of `original`'s with the same value.
fn retained_headers(
    patched: Value,
    original: &Map<String, Value>,
) -> Result<Map<String, Value>, ResultPatchFailure> {
    match patched {
        Value::Object(headers)
            if headers
                .iter()
                .all(|(name, value)| original.get(name) == Some(value)) =>
        {
            Ok(headers)
        }
        _ => Err(ResultPatchFailure::Headers),
    }
}

/// Redact a body the patch changed: joining fragments can rebuild a secret
/// that the first pass couldn't see. Base64 is refused because its decoded
/// bytes were redacted before encoding and can't be checked here.
fn changed_body(
    encoding: &Value,
    body: Value,
    redactor: &SecretRedactor,
) -> Result<(&'static str, Value), ResultPatchFailure> {
    match (encoding.as_str(), body) {
        (Some("json"), mut body) => {
            scrub_json(&mut body, redactor);
            Ok(("json", body))
        }
        (Some("text"), Value::String(text)) => {
            Ok(("text", Value::String(redactor.text(&text).into_owned())))
        }
        _ => Err(ResultPatchFailure::Body),
    }
}
