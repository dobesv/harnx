//! Operator jaq patches on tool arguments (`--tool-call-patch`).
//!
//! Patches run before schema validation and request encoding, so every later
//! check applies to what they return and a failure sends nothing.

use std::borrow::Cow;

use harnx_jaq_patch::PatchPipeline;
use serde_json::{json, Value};

use super::{
    error::{DispatchConfigError, DispatchError, DispatchResult},
    limits::DispatchLimits,
    patches::{compile_pipeline, describe_stage},
};

/// The compiled call patches of one server.
pub(super) struct CallPatches(PatchPipeline);

/// Why a patch's arguments were refused. The text reaches agents and logs, so
/// no variant may carry argument data.
#[derive(Debug, thiserror::Error)]
enum CallPatchFailure {
    #[error("{0}")]
    Stage(String),
    #[error(
        "--tool-call-patch returned a value that isn't an object with only name and arguments"
    )]
    Shape,
    #[error("--tool-call-patch changed the operation name")]
    Name,
}

impl CallPatches {
    pub(super) fn compile(expressions: &[String]) -> Result<Self, DispatchConfigError> {
        compile_pipeline("--tool-call-patch", expressions).map(Self)
    }

    /// The arguments to validate and encode for one call. Patched arguments
    /// are held to the same `limits` as the agent's own.
    pub(super) fn arguments<'a>(
        &self,
        tool: &str,
        args: &'a Value,
        limits: DispatchLimits,
    ) -> DispatchResult<Cow<'a, Value>> {
        if self.0.is_empty() {
            return Ok(Cow::Borrowed(args));
        }
        let patched = self
            .rewrite(tool, args)
            .map_err(|failure| DispatchError::call_patch(&failure.to_string()))?;
        limits.check_args(&patched)?;
        Ok(Cow::Owned(patched))
    }

    fn rewrite(&self, tool: &str, args: &Value) -> Result<Value, CallPatchFailure> {
        let output = self
            .0
            .apply(json!({"name": tool, "arguments": args}))
            .map_err(|error| CallPatchFailure::Stage(describe_stage(&error)))?;
        patched_arguments(output, tool)
    }
}

fn patched_arguments(output: Value, tool: &str) -> Result<Value, CallPatchFailure> {
    let Value::Object(mut fields) = output else {
        return Err(CallPatchFailure::Shape);
    };
    let name = fields.remove("name").ok_or(CallPatchFailure::Shape)?;
    let arguments = fields.remove("arguments").ok_or(CallPatchFailure::Shape)?;
    if !fields.is_empty() {
        return Err(CallPatchFailure::Shape);
    }
    if name != tool {
        return Err(CallPatchFailure::Name);
    }
    Ok(arguments)
}
