//! A hardened jaq evaluator for operator-supplied JSON patches.
//!
//! Operators pass jaq expressions on the command line (`--spec-patch` in
//! `harnx-openapi-tools`, the MCP adapters' message patch flags) to rewrite a
//! JSON value before harnx uses it. This crate compiles those expressions once
//! at startup and runs them as an ordered pipeline on a [`serde_json::Value`].
//!
//! ```
//! use harnx_jaq_patch::{PatchLimits, PatchPipeline};
//! use serde_json::json;
//!
//! let expressions = vec![
//!     // jaq won't assign through a missing parent, so start from `{}`.
//!     r#".arguments = ((.arguments // {}) + {subId: "1234"})"#.to_string(),
//!     ".arguments |= del(.debug)".to_string(),
//! ];
//! let pipeline =
//!     PatchPipeline::compile("--tool-call-patch", &expressions, PatchLimits::default())
//!         .expect("valid patches");
//! let patched = pipeline
//!     .apply(json!({"name": "search", "arguments": {"debug": true}}))
//!     .expect("patch applies");
//! assert_eq!(patched, json!({"name": "search", "arguments": {"subId": "1234"}}));
//! ```
//!
//! # Contract
//!
//! * **Trusted code.** Patches come from operator configuration and are
//!   treated like the rest of it. There is no CPU or time bound: a patch that
//!   loops forever hangs its caller, and one that builds a deeply nested value
//!   can exhaust the stack. The limits in [`PatchLimits`] bound data only.
//!   The crate's own conversions are stack-safe for message data: inputs are
//!   depth-checked before conversion, `fromjson` refuses text nested deeper
//!   than the default depth limit, and outputs are depth-checked with an
//!   explicit stack before serialization. jaq's own builtins (comparison,
//!   `tojson`, path updates, dropping values) still recurse, so a patch that
//!   itself builds nesting far past the limit can overflow the stack inside
//!   jaq before the output check runs.
//! * **No host effects.** `env`, `now`, `debug`, `stderr`, `halt`,
//!   `halt_error`, `input`/`inputs` and the ambient-timezone time builtins
//!   are removed from the compiled tables, so using one is a compile failure.
//!   No global variables are declared (`$ENV` and every other `$name` fail to
//!   compile). `import`/`include` and data imports are rejected without any
//!   file or network I/O.
//! * **Nothing exits the process.** A halt is classified as a failure instead
//!   of going through jaq's `unwrap_valr`, which calls `std::process::exit`.
//! * **Exactly one output per stage.** `empty`, multiple outputs and runtime
//!   errors (including one after the first output) fail the stage.
//! * **Sanitized errors.** Failures carry the flag name, the 1-based patch
//!   index and a failure kind with numeric limit details. They never contain
//!   expression text, the patched value or jaq's error text, which can quote
//!   its input.
//! * **No expressions is the identity**, and [`PatchPipeline::apply`] then
//!   returns the value without serializing it.
//!
//! [`PatchPipeline`] is the whole contract in one type. Callers with extra
//! per-stage policy (such as `--spec-patch`, which requires an object after
//! every stage) can build on the primitives: [`check_patch_count`],
//! [`check_expression_size`], [`Patch`] and [`check_document`].

mod compile;
mod document;
mod error;
mod fromjson;
mod limits;
mod patch;
mod pipeline;
mod run;
mod val_depth;

pub use compile::check_expression_size;
pub use document::check_document;
pub use error::{
    CompileFailure, DocumentFailure, PatchError, PipelineCompileError, RunFailure, StageFailure,
    TooManyPatches,
};
pub use limits::{
    check_patch_count, PatchLimits, MAX_PATCH_COUNT, MAX_PATCH_DOCUMENT_BYTES,
    MAX_PATCH_DOCUMENT_DEPTH, MAX_PATCH_EXPRESSION_BYTES,
};
pub use patch::Patch;
pub use pipeline::PatchPipeline;
