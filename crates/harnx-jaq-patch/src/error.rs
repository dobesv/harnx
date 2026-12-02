//! Sanitized failure types.
//!
//! Every type here holds only static text, the caller's flag name, indexes
//! and numeric sizes. None can hold expression text, patched values or jaq
//! error text, so their `Display` and `Debug` output is safe to log.

/// More expressions than [`crate::PatchLimits::max_patch_count`] allows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("too many patches ({count}; limit {limit})")]
pub struct TooManyPatches {
    /// Number of expressions supplied.
    pub count: usize,
    /// The configured limit.
    pub limit: usize,
}

/// Why one expression could not be compiled.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CompileFailure {
    /// The expression source is over the size limit.
    #[error("exceeds the expression size limit ({bytes} bytes; limit {limit} bytes)")]
    TooLarge {
        /// Expression size in UTF-8 bytes.
        bytes: usize,
        /// The configured limit.
        limit: usize,
    },
    /// Parse, load or compile failure, including a disabled builtin, an
    /// undeclared `$variable` or an import.
    #[error("did not compile")]
    Invalid,
}

/// Why running one compiled expression failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RunFailure {
    /// jaq raised an error, before or after the first output.
    #[error("failed during evaluation")]
    Runtime,
    /// jaq asked to halt. Unreachable with `halt` removed; kept so a halt can
    /// never reach code that exits the process.
    #[error("attempted to halt; patches cannot halt the process")]
    Halt,
    /// The expression produced no output (for example `empty`).
    #[error("produced no output; expected exactly one value")]
    NoOutput,
    /// The expression produced more than one output.
    #[error("produced multiple outputs; expected exactly one value")]
    MultipleOutputs,
    /// The input or output could not be converted between jaq and JSON (for
    /// example a NaN or non-string object key in the output).
    #[error("produced a value that is not valid JSON")]
    NotValidJson,
}

/// A value outside the per-stage data limits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DocumentFailure {
    /// The value could not be serialized to measure it.
    #[error("is not valid JSON")]
    NotSerializable,
    /// The serialized value is over the size limit.
    #[error("exceeds the per-stage document size limit ({bytes} bytes; limit {limit} bytes)")]
    TooLarge {
        /// Serialized size in bytes.
        bytes: usize,
        /// The configured limit.
        limit: usize,
    },
    /// The value nests deeper than the depth limit.
    #[error("exceeds the per-stage document depth limit (depth {depth}; limit {limit})")]
    TooDeep {
        /// Nesting depth of the value.
        depth: usize,
        /// The configured limit.
        limit: usize,
    },
}

/// How one pipeline stage failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum StageFailure {
    /// The value entering the stage is outside the data limits.
    #[error("input {0}")]
    Input(DocumentFailure),
    /// Running the expression failed.
    #[error("{0}")]
    Run(RunFailure),
    /// The stage's output is outside the data limits.
    #[error("output {0}")]
    Output(DocumentFailure),
}

/// A compile-time failure of a [`crate::PatchPipeline`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PipelineCompileError {
    /// Too many expressions for the flag.
    #[error("{flag}: {failure}")]
    TooMany {
        /// The flag the expressions came from.
        flag: &'static str,
        /// Count and limit.
        failure: TooManyPatches,
    },
    /// One expression failed to compile.
    #[error("{flag} patch {index} of {total} {failure}")]
    Stage {
        /// The flag the expression came from.
        flag: &'static str,
        /// 1-based position of the expression.
        index: usize,
        /// Number of expressions for the flag.
        total: usize,
        /// What went wrong.
        failure: CompileFailure,
    },
}

/// A runtime failure of a [`crate::PatchPipeline`]: the flag, the 1-based
/// stage index and the failure kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{flag} patch {index} of {total} {failure}")]
pub struct PatchError {
    /// The flag the failing expression came from.
    pub flag: &'static str,
    /// 1-based position of the failing stage.
    pub index: usize,
    /// Number of stages in the pipeline.
    pub total: usize,
    /// What went wrong.
    pub failure: StageFailure,
}
