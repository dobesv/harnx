//! One compiled patch expression.

use serde_json::Value;

use crate::compile::{check_expression_size, compile_filter, JsonFilter};
use crate::error::{CompileFailure, StageFailure};
use crate::limits::PatchLimits;
use crate::run::run_filter;

/// One compiled patch expression.
///
/// `Debug` shows nothing of the expression, whose constants may hold
/// operator secrets.
pub struct Patch {
    filter: JsonFilter,
    max_output_depth: usize,
}

impl std::fmt::Debug for Patch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Patch").finish_non_exhaustive()
    }
}

impl Patch {
    /// Check the expression's size, then compile it with the disabled
    /// builtins removed and no global variables. `limits.max_document_depth`
    /// also bounds every output of [`Patch::run`].
    pub fn compile(expression: &str, limits: &PatchLimits) -> Result<Self, CompileFailure> {
        check_expression_size(expression, limits)?;
        let filter = compile_filter(expression)?;
        Ok(Self {
            filter,
            max_output_depth: limits.max_document_depth,
        })
    }

    /// Run the expression on `input`. It must produce exactly one output,
    /// and no error may follow that output.
    ///
    /// An output nested deeper than the depth limit fails with
    /// [`StageFailure::Output`] holding [`crate::DocumentFailure::TooDeep`].
    /// That check walks the result without recursion, so a patch that builds
    /// deep nesting from shallow data is rejected before conversion to JSON.
    /// Other failures are [`StageFailure::Run`]. The input isn't checked and
    /// the output's size isn't either; see [`crate::check_document`].
    pub fn run(&self, input: Value) -> Result<Value, StageFailure> {
        run_filter(&self.filter, input, self.max_output_depth)
    }
}
