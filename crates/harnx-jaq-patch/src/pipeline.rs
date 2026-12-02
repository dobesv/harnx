//! An ordered list of compiled patches for one flag.

use serde_json::Value;

use crate::document::check_document;
use crate::error::{PatchError, PipelineCompileError, StageFailure};
use crate::limits::{check_patch_count, PatchLimits};
use crate::patch::Patch;

/// The compiled expressions of one repeatable flag, applied in order. The
/// output of stage N is the input of stage N+1.
///
/// Compile once at startup with [`PatchPipeline::compile`], then call
/// [`PatchPipeline::apply`] per value. `Debug` shows the flag and stage count
/// only.
pub struct PatchPipeline {
    flag: &'static str,
    stages: Vec<Patch>,
    limits: PatchLimits,
}

impl std::fmt::Debug for PatchPipeline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PatchPipeline")
            .field("flag", &self.flag)
            .field("stages", &self.stages.len())
            .field("limits", &self.limits)
            .finish()
    }
}

impl PatchPipeline {
    /// A pipeline with no stages: [`PatchPipeline::apply`] returns its input.
    pub fn empty(flag: &'static str) -> Self {
        Self {
            flag,
            stages: Vec::new(),
            limits: PatchLimits::default(),
        }
    }

    /// Compile `expressions` for `flag` (for example `"--tool-call-patch"`).
    ///
    /// Errors name the flag and the failing expression's 1-based index,
    /// never its text.
    pub fn compile(
        flag: &'static str,
        expressions: &[String],
        limits: PatchLimits,
    ) -> Result<Self, PipelineCompileError> {
        check_patch_count(expressions.len(), &limits)
            .map_err(|failure| PipelineCompileError::TooMany { flag, failure })?;
        let total = expressions.len();
        let stages = expressions
            .iter()
            .enumerate()
            .map(|(index, expression)| {
                Patch::compile(expression, &limits).map_err(|failure| PipelineCompileError::Stage {
                    flag,
                    index: index + 1,
                    total,
                    failure,
                })
            })
            .collect::<Result<_, _>>()?;
        Ok(Self {
            flag,
            stages,
            limits,
        })
    }

    /// The flag these expressions came from.
    pub fn flag(&self) -> &'static str {
        self.flag
    }

    /// Whether the pipeline has no stages.
    pub fn is_empty(&self) -> bool {
        self.stages.is_empty()
    }

    /// Number of stages.
    pub fn len(&self) -> usize {
        self.stages.len()
    }

    /// Run every stage in order on `value`.
    ///
    /// With no stages this returns `value` untouched, without serializing
    /// it. Otherwise the input and every stage's output are checked against
    /// the data limits, and each stage must produce exactly one value.
    pub fn apply(&self, value: Value) -> Result<Value, PatchError> {
        if self.stages.is_empty() {
            return Ok(value);
        }
        check_document(&value, &self.limits)
            .map_err(|failure| self.error(1, StageFailure::Input(failure)))?;
        self.stages
            .iter()
            .enumerate()
            .try_fold(value, |current, (index, stage)| {
                self.run_stage(index + 1, stage, current)
            })
    }

    fn run_stage(&self, index: usize, stage: &Patch, input: Value) -> Result<Value, PatchError> {
        let output = stage
            .run(input)
            .map_err(|failure| self.error(index, failure))?;
        check_document(&output, &self.limits)
            .map_err(|failure| self.error(index, StageFailure::Output(failure)))?;
        Ok(output)
    }

    fn error(&self, index: usize, failure: StageFailure) -> PatchError {
        PatchError {
            flag: self.flag,
            index,
            total: self.stages.len(),
            failure,
        }
    }
}
