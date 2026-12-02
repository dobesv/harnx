//! Data limits for patch expressions and the values they transform.

use crate::error::TooManyPatches;

/// Default cap on the number of patch expressions in one pipeline.
pub const MAX_PATCH_COUNT: usize = 32;

/// Default cap on one patch expression's source size, in UTF-8 bytes.
pub const MAX_PATCH_EXPRESSION_BYTES: usize = 4096;

/// Default cap on the serialized size of each stage's input and output, in
/// bytes.
pub const MAX_PATCH_DOCUMENT_BYTES: usize = 8 * 1024 * 1024;

/// Default cap on the nesting depth of each stage's input and output.
pub const MAX_PATCH_DOCUMENT_DEPTH: usize = 128;

/// Data limits for patches. They bound data, not execution: a patch is
/// trusted operator code, and no CPU, time or memory bound is made for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PatchLimits {
    /// Maximum number of patch expressions.
    pub max_patch_count: usize,
    /// Maximum source size of one patch expression, in UTF-8 bytes.
    pub max_expression_bytes: usize,
    /// Maximum serialized size of each stage's input and output.
    pub max_document_bytes: usize,
    /// Maximum nesting depth of each stage's input and output. Objects and
    /// arrays count one level each, and so does a scalar leaf.
    pub max_document_depth: usize,
}

impl Default for PatchLimits {
    fn default() -> Self {
        Self {
            max_patch_count: MAX_PATCH_COUNT,
            max_expression_bytes: MAX_PATCH_EXPRESSION_BYTES,
            max_document_bytes: MAX_PATCH_DOCUMENT_BYTES,
            max_document_depth: MAX_PATCH_DOCUMENT_DEPTH,
        }
    }
}

/// Reject a pipeline with more expressions than the limit allows.
pub fn check_patch_count(count: usize, limits: &PatchLimits) -> Result<(), TooManyPatches> {
    if count > limits.max_patch_count {
        return Err(TooManyPatches {
            count,
            limit: limits.max_patch_count,
        });
    }
    Ok(())
}
