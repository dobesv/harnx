//! Shared helpers for the evaluator tests.

use harnx_jaq_patch::{PatchError, PatchLimits, PatchPipeline, PipelineCompileError};
use serde_json::Value;

pub const FLAG: &str = "--test-patch";

pub fn owned(expressions: &[&str]) -> Vec<String> {
    expressions.iter().map(|e| e.to_string()).collect()
}

pub fn compile(expressions: &[&str]) -> Result<PatchPipeline, PipelineCompileError> {
    compile_limited(expressions, PatchLimits::default())
}

pub fn compile_limited(
    expressions: &[&str],
    limits: PatchLimits,
) -> Result<PatchPipeline, PipelineCompileError> {
    PatchPipeline::compile(FLAG, &owned(expressions), limits)
}

pub fn apply(expressions: &[&str], input: Value) -> Result<Value, PatchError> {
    compile(expressions)
        .expect("expressions compile")
        .apply(input)
}
