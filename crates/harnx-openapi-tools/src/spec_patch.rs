//! Operator-supplied, ordered jaq source patches for a specification.
//!
//! The tool server CLI exposes this as the repeatable `--spec-patch <JAQ>`
//! argument ([`crate::cli`]); operation selection is the library seam behind
//! the `--include-operation` flag in [`crate::select`].
//!
//! The jaq evaluator itself, with its disabled host-effect builtins, import
//! rejection, data limits and sanitized failures, is the shared
//! [`harnx_jaq_patch`] crate. This module adds the specification policy on
//! top of it:
//!
//! * Patches are literal argv/config values supplied by the operator: they
//!   are trusted code, exactly like the rest of the server configuration.
//!   Specification or model data is never treated as code. No patch list is
//!   the identity — the document is returned unchanged.
//! * Patches apply in occurrence order to the in-memory parsed document
//!   root, before security/media/reference/normalization passes, and the
//!   effective (patched) source drives both discovery and dispatch
//!   ([`crate::Catalog::build_patched`] normalizes the patched document).
//! * Each stage is an ordinary jaq transform that must produce exactly one
//!   JSON object; the output of stage N is the input of stage N+1. Zero
//!   outputs, multiple outputs, a non-object output, or a runtime error
//!   after the first output all fail the whole patch application atomically
//!   — a failed patch never yields a half-patched document.
//! * Each stage is compiled only after the previous one ran, and its input
//!   limits are checked before it compiles, so a failure always names the
//!   first stage that went wrong.
//! * Failures are reported by one-based index and failure category only:
//!   never the expression text, the document content, or the underlying
//!   jaq error chain. Trusted code or not, spec patches may embed operator
//!   values, and a deterministic, secret-free listing must not echo them.
//! * The limits in [`SpecPatchLimits`] are data limits, not fuel: they bound
//!   patch count, per-expression source size and per-stage document
//!   size/depth. Bad trusted code may still hang or exhaust startup; this
//!   evaluator makes no sandbox or resource-isolation claim.

use harnx_jaq_patch::{
    check_document, check_expression_size, check_patch_count, Patch, PatchLimits, RunFailure,
    StageFailure, TooManyPatches,
};
use serde_json::Value;

use crate::document::SpecDocument;
use crate::error::{SpecError, SpecResult};

/// Default cap on the number of `--spec-patch` occurrences.
pub const MAX_SPEC_PATCH_COUNT: usize = harnx_jaq_patch::MAX_PATCH_COUNT;

/// Default cap on one patch expression's source size, in UTF-8 bytes.
pub const MAX_SPEC_PATCH_EXPRESSION_BYTES: usize = harnx_jaq_patch::MAX_PATCH_EXPRESSION_BYTES;

/// Default cap on the serialized size of each stage's input and output
/// document, in bytes.
pub const MAX_SPEC_PATCH_DOCUMENT_BYTES: usize = harnx_jaq_patch::MAX_PATCH_DOCUMENT_BYTES;

/// Default cap on the nesting depth of each stage's input and output
/// document.
pub const MAX_SPEC_PATCH_DOCUMENT_DEPTH: usize = harnx_jaq_patch::MAX_PATCH_DOCUMENT_DEPTH;

/// Data limits for spec patches. These bound data, not execution: a patch is
/// trusted operator code, and no sandbox or fuel guarantee is made for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpecPatchLimits {
    /// Maximum number of patch expressions.
    pub max_patch_count: usize,
    /// Maximum source size of one patch expression, in UTF-8 bytes.
    pub max_expression_bytes: usize,
    /// Maximum serialized size of each stage's input and output document.
    pub max_document_bytes: usize,
    /// Maximum nesting depth of each stage's input and output document.
    pub max_document_depth: usize,
}

impl Default for SpecPatchLimits {
    fn default() -> Self {
        Self {
            max_patch_count: MAX_SPEC_PATCH_COUNT,
            max_expression_bytes: MAX_SPEC_PATCH_EXPRESSION_BYTES,
            max_document_bytes: MAX_SPEC_PATCH_DOCUMENT_BYTES,
            max_document_depth: MAX_SPEC_PATCH_DOCUMENT_DEPTH,
        }
    }
}

impl From<SpecPatchLimits> for PatchLimits {
    fn from(limits: SpecPatchLimits) -> Self {
        Self {
            max_patch_count: limits.max_patch_count,
            max_expression_bytes: limits.max_expression_bytes,
            max_document_bytes: limits.max_document_bytes,
            max_document_depth: limits.max_document_depth,
        }
    }
}

/// The failure detail when a stage's output is not an object.
const NOT_JSON_OBJECT: &str = "produced output that is not a JSON object";

/// The spec-patch wording of a runtime failure: a stage must produce one
/// JSON object, and halting would stop the server.
fn run_failure_detail(failure: RunFailure) -> &'static str {
    match failure {
        RunFailure::Runtime => "failed during evaluation",
        RunFailure::Halt => "attempted to halt; patches cannot halt the server",
        RunFailure::NoOutput => "produced no output; expected exactly one JSON object",
        RunFailure::MultipleOutputs => {
            "produced multiple outputs; expected exactly one JSON object"
        }
        RunFailure::NotValidJson => "produced a value that is not valid JSON",
    }
}

/// The spec-patch wording of a failure from [`Patch::run`]. An output that
/// is too deep reads as the same output limit failure
/// [`ensure_document_within`] reports.
fn stage_failure_detail(failure: StageFailure) -> String {
    match failure {
        StageFailure::Run(failure) => run_failure_detail(failure).to_string(),
        other => other.to_string(),
    }
}

fn patch_error(stage: usize, total: usize, detail: impl std::fmt::Display) -> SpecError {
    SpecError::spec_patch(format!("patch {stage} of {total} {detail}"))
}

fn too_many_patches(failure: TooManyPatches) -> SpecError {
    SpecError::spec_patch(failure.to_string())
}

/// Enforce the per-stage data limits on one side of a stage boundary.
fn ensure_document_within(
    value: &Value,
    limits: &PatchLimits,
    stage: usize,
    total: usize,
    role: &str,
) -> SpecResult<()> {
    check_document(value, limits)
        .map_err(|failure| patch_error(stage, total, format!("{role} {failure}")))
}

/// Check one expression's size and compile it, reporting a sanitized
/// failure for its stage.
fn compile_stage(
    expression: &str,
    limits: &PatchLimits,
    stage: usize,
    total: usize,
) -> SpecResult<Patch> {
    Patch::compile(expression, limits).map_err(|failure| patch_error(stage, total, failure))
}

/// Apply the ordered patch list to a JSON value tree. No patches is the
/// identity.
fn apply_value_patches(
    root: &Value,
    patches: &[String],
    limits: SpecPatchLimits,
) -> SpecResult<Value> {
    let limits = PatchLimits::from(limits);
    check_patch_count(patches.len(), &limits).map_err(too_many_patches)?;
    let total = patches.len();
    let mut current = root.clone();
    for (index, expression) in patches.iter().enumerate() {
        let stage = index + 1;
        check_expression_size(expression, &limits)
            .map_err(|failure| patch_error(stage, total, failure))?;
        ensure_document_within(&current, &limits, stage, total, "input")?;
        let patch = compile_stage(expression, &limits, stage, total)?;
        let output = patch
            .run(current)
            .map_err(|failure| patch_error(stage, total, stage_failure_detail(failure)))?;
        if !output.is_object() {
            return Err(patch_error(stage, total, NOT_JSON_OBJECT));
        }
        ensure_document_within(&output, &limits, stage, total, "output")?;
        current = output;
    }
    Ok(current)
}

/// Compile-check a patch list without a document: the count, source-size and
/// compile categories, but not runtime or cardinality failures, can be
/// validated before a specification is loaded. The server (T4) uses this
/// for offline configuration validation.
// qual:api — offline configuration validation seam for the T4 server CLI;
// tests exercise the same entry point.
pub fn validate_spec_patches(patches: &[String], limits: SpecPatchLimits) -> SpecResult<()> {
    let limits = PatchLimits::from(limits);
    check_patch_count(patches.len(), &limits).map_err(too_many_patches)?;
    let total = patches.len();
    for (index, expression) in patches.iter().enumerate() {
        compile_stage(expression, &limits, index + 1, total)?;
    }
    Ok(())
}

/// The sanitized failure category for a patched document that fails
/// re-validation or normalization: variant shape only, never the error's
/// message, context or reference fields, so no patched document content
/// can be echoed.
fn document_failure_category(error: &SpecError) -> &'static str {
    match error {
        SpecError::Unsupported { .. } => {
            "left a document that uses a specification feature this crate does not support"
        }
        SpecError::Invalid { .. } => {
            "left a document that is not a structurally valid specification"
        }
        SpecError::UnresolvedRef { .. } => {
            "left a document with a reference that cannot be resolved"
        }
        _ => "left a document that is not a usable specification",
    }
}

/// Sanitize a document-derived failure raised from the source left after
/// the final patch stage (root re-validation or any deeper normalization).
///
/// The document after patching may embed operator secrets from the patch
/// list, so its own diagnostics — which carry pointers, reference strings
/// and message text from the document — must not be echoed. The failure is
/// described as the state the final stage left behind, never as causation
/// by that stage's expression, and carries the final stage's index and a
/// safe category only. Source-independent operator diagnostics (server-name
/// configuration, selector problems) pass through verbatim; the no-patch
/// path never routes through this seam and keeps its located errors.
pub(crate) fn post_patch_failure(patches: &[String], error: SpecError) -> SpecError {
    let total = patches.len();
    match &error {
        SpecError::Config(_) | SpecError::SpecPatch(_) => error,
        _ => patch_error(total, total, document_failure_category(&error)),
    }
}

/// Apply the ordered patch list to a parsed specification, returning the
/// effective source document that normalization must consume.
///
/// The patched root is re-validated as a specification, so a patch that
/// breaks the document shape fails here instead of producing a catalog from
/// a half-patched source. No patches returns the document unchanged, and
/// with no patches the re-validation error is the caller's ordinary
/// document diagnostic. With patches applied, the re-validation failure is
/// reported as a sanitized patch failure — final stage index and failure
/// category only — because the patched document may embed operator
/// secrets from the patch list, and its content must not be echoed.
pub fn apply_spec_patches(
    document: &SpecDocument,
    patches: &[String],
    limits: SpecPatchLimits,
) -> SpecResult<SpecDocument> {
    let root = apply_value_patches(&document.root, patches, limits)?;
    if patches.is_empty() {
        return SpecDocument::from_value(root);
    }
    // The patched document may embed operator secrets from the patch list,
    // so its re-validation error must not echo document content. Report
    // the final stage's index and a failure category only, like every
    // other patch failure.
    SpecDocument::from_value(root).map_err(|error| {
        let total = patches.len();
        patch_error(total, total, document_failure_category(&error))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn document(value: Value) -> SpecDocument {
        SpecDocument::from_value(value).unwrap()
    }

    fn minimal() -> Value {
        json!({"swagger": "2.0", "paths": {}, "info": {"title": "T", "version": "1"}})
    }

    fn apply(root: &Value, patches: &[&str]) -> SpecResult<Value> {
        apply_limited(root, patches, SpecPatchLimits::default())
    }

    fn apply_limited(root: &Value, patches: &[&str], limits: SpecPatchLimits) -> SpecResult<Value> {
        let owned: Vec<String> = patches.iter().map(|patch| patch.to_string()).collect();
        apply_value_patches(root, &owned, limits)
    }

    #[test]
    fn empty_patch_list_is_identity() {
        harnx_core::require_nextest();
        let root = minimal();
        assert_eq!(apply(&root, &[]).unwrap(), root);
        let document = document(root.clone());
        let patched = apply_spec_patches(&document, &[], SpecPatchLimits::default()).unwrap();
        assert_eq!(patched.root, root);
    }

    /// A patch that plants a sentinel and breaks the document: the
    /// re-validation failure must report the stage index and a failure
    /// category only, in every rendered format — never the document
    /// content the patch wrote.
    #[test]
    fn patched_document_revalidation_failure_is_sanitized() {
        use std::error::Error as StdError;
        harnx_core::require_nextest();
        const SENTINEL: &str = "s3cr3t-patch-sentinel-value";
        let document = document(minimal());
        // Unknown Swagger version: `from_value` would echo the version
        // string, so the sentinel rides exactly the echo path.
        let patches = vec![format!(r#".swagger = "2.0-{SENTINEL}""#)];
        let error =
            apply_spec_patches(&document, &patches, SpecPatchLimits::default()).unwrap_err();
        assert!(matches!(error, SpecError::SpecPatch(_)), "{error:?}");
        let rendered = error.to_string();
        assert!(rendered.contains("patch 1 of 1"), "{rendered}");
        assert!(
            rendered.contains("uses a specification feature this crate does not support"),
            "the safe failure category must be preserved: {rendered}"
        );
        assert!(!rendered.contains(SENTINEL), "{rendered}");
        // The Debug render and the error chain carry the same sanitized
        // payload; nothing deeper may retain the document.
        let debugged = format!("{error:?}");
        assert!(debugged.contains("patch 1 of 1"), "{debugged}");
        assert!(!debugged.contains(SENTINEL), "{debugged}");
        assert!(
            StdError::source(&error).is_none(),
            "no error chain may carry the patched document"
        );
    }

    #[test]
    fn patched_structurally_invalid_document_is_a_sanitized_patch_failure() {
        harnx_core::require_nextest();
        const SENTINEL: &str = "s3cr3t-struct-sentinel";
        let document = document(minimal());
        // Removing `paths` makes the document structurally invalid; the
        // sentinel rides along in an unrelated field the patch also sets.
        let patches = vec![
            "del(.paths)".to_string(),
            format!(r#".info.title = "{SENTINEL}""#),
        ];
        let error =
            apply_spec_patches(&document, &patches, SpecPatchLimits::default()).unwrap_err();
        let rendered = error.to_string();
        assert!(rendered.contains("patch 2 of 2"), "{rendered}");
        assert!(
            rendered.contains("not a structurally valid specification"),
            "{rendered}"
        );
        assert!(!rendered.contains(SENTINEL), "{rendered}");
        assert!(!format!("{error:?}").contains(SENTINEL), "{error:?}");
        // The no-patch identity keeps ordinary document diagnostics.
        let source_error = SpecDocument::from_value(serde_json::json!({"x": 1})).unwrap_err();
        assert!(
            !matches!(source_error, SpecError::SpecPatch(_)),
            "{source_error}"
        );
    }

    #[test]
    fn patches_apply_in_order_and_depend_on_each_other() {
        harnx_core::require_nextest();
        let output = apply(
            &minimal(),
            &[".info.title = \"x\"", ".info.version = .info.title"],
        )
        .unwrap();
        assert_eq!(output["info"]["title"], json!("x"));
        assert_eq!(output["info"]["version"], json!("x"));
    }

    #[test]
    fn full_jaq_transforms_remain_available() {
        harnx_core::require_nextest();
        let root = json!({"swagger": "2.0", "paths": {}, "list": [3, 1, 2]});
        let output = apply(
            &root,
            &[
                ".list |= sort",
                ".extra = {\"a\": 1} | .extra |= with_entries(.value += 1)",
                ".names = [.list[] | tostring] | .names |= join(\",\")",
            ],
        )
        .unwrap();
        assert_eq!(output["list"], json!([1, 2, 3]));
        assert_eq!(output["extra"], json!({"a": 2}));
        assert_eq!(output["names"], json!("1,2,3"));
    }

    #[test]
    fn key_order_survives_patching() {
        harnx_core::require_nextest();
        let root = json!({"swagger": "2.0", "paths": {}, "zeta": 1, "alpha": 2});
        let keys: Vec<String> = root.as_object().unwrap().keys().cloned().collect();
        let output = apply(&root, &[".zeta = 9", ".new = true"]).unwrap();
        assert_eq!(
            output
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect::<Vec<_>>(),
            [&keys[..], &["new".to_string()][..]].concat()
        );
    }

    #[test]
    fn malformed_expression_fails_without_leaking_it() {
        harnx_core::require_nextest();
        let error = apply(&minimal(), &[".info.title = "])
            .unwrap_err()
            .to_string();
        assert!(error.contains("patch 1 of 1"), "{error}");
        assert!(error.contains("did not compile"), "{error}");
        assert!(!error.contains(".info.title"), "{error}");
    }

    #[test]
    fn zero_multiple_nonobject_and_late_errors_fail_sanitized() {
        harnx_core::require_nextest();
        for (patches, detail) in [
            (vec!["empty"], "produced no output"),
            (vec!["., ."], "produced multiple outputs"),
            (vec![".swagger"], "not a JSON object"),
            (vec!["error(\"boom-secret\")"], "failed during evaluation"),
            (
                vec!["., error(\"late-secret\")"],
                "failed during evaluation",
            ),
        ] {
            let error = apply(&minimal(), &patches).unwrap_err().to_string();
            assert!(error.contains("patch 1 of 1"), "{error}");
            assert!(error.contains(detail), "{error}");
            assert!(!error.contains("secret"), "{error}");
            assert!(!error.contains("boom"), "{error}");
            assert!(!error.contains("late"), "{error}");
        }
    }

    #[test]
    fn document_content_never_reaches_error_text() {
        harnx_core::require_nextest();
        // The first patch plants a sentinel inside the document; the second
        // fails at runtime. The failure text must carry the patch index and
        // category only — neither the sentinel nor the expression.
        let error = apply(&minimal(), &[".paths = \"TOKEN-SECRET\"", "error(.paths)"])
            .unwrap_err()
            .to_string();
        assert!(error.contains("patch 2 of 2"), "{error}");
        assert!(error.contains("failed during evaluation"), "{error}");
        assert!(!error.contains("TOKEN-SECRET"), "{error}");
        assert!(!error.contains("error(.paths)"), "{error}");
    }

    #[test]
    fn host_effect_builtins_fail_to_compile() {
        harnx_core::require_nextest();
        for expression in [
            "now",
            "now | tostring",
            "env",
            "$ENV",
            ".x = env.PATH",
            "debug",
            "debug(.paths)",
            "stderr",
            "halt",
            "halt(0)",
            "halt_error",
            "halt_error(1)",
            "input",
            "inputs",
            "localtime",
            "strflocaltime(\"%Y\")",
            // Ambient timezone database: `strptime/1` (string input piped,
            // format as the argument) reaches Jiff's global zoneinfo/TZDIR
            // data even for an explicit UTC offset. The call below is a
            // syntactically valid unary use that compiles against the
            // unfiltered jaq std table, so rejecting it proves the builtin
            // removal, not an arity typo.
            ".dates = [\"2024-01-02\" | strptime(\"%Y-%m-%d\")]",
            "$undeclared",
        ] {
            let Err(error) = apply(&minimal(), &[expression]) else {
                panic!("{expression:?} must be rejected");
            };
            let error = error.to_string();
            assert!(error.contains("did not compile"), "{expression:?}: {error}");
            assert!(!error.contains(expression), "{expression:?}: {error}");
        }
    }

    #[test]
    fn a_halt_is_classified_as_patch_failure_not_process_exit() {
        harnx_core::require_nextest();
        // halt/1 and its wrapper defs are removed, so this only proves the
        // compile-time rejection; the Exn::Halt classification is defensive.
        assert!(apply(&minimal(), &["halt", "."]).is_err());
        assert!(apply(&minimal(), &["halt(3)"]).is_err());
    }

    #[test]
    fn module_and_data_imports_are_rejected() {
        harnx_core::require_nextest();
        for expression in [
            "include \"sibling\"; .",
            "import \"helper\" as helper; .",
            "import \"data.json\" as $data; .",
        ] {
            let Err(error) = apply(&minimal(), &[expression]) else {
                panic!("{expression:?} must be rejected");
            };
            let error = error.to_string();
            assert!(error.contains("did not compile"), "{expression:?}: {error}");
            assert!(!error.contains("sibling"), "{error}");
            assert!(!error.contains("helper"), "{error}");
        }
    }

    #[test]
    fn limits_are_enforced() {
        harnx_core::require_nextest();
        let many: Vec<String> = (0..33).map(|_| ".".to_string()).collect();
        let error = apply_value_patches(&minimal(), &many, SpecPatchLimits::default())
            .unwrap_err()
            .to_string();
        assert!(error.contains("too many patches (33; limit 32)"), "{error}");

        let big = format!(".a = {}", "1 + ".repeat(3000));
        let error = apply(&minimal(), &[&big]).unwrap_err().to_string();
        assert!(error.contains("expression size limit"), "{error}");
        assert!(!error.contains("1 + 1"), "{error}");

        // Tiny document-byte limit: the stage input already exceeds it.
        let tiny_bytes = SpecPatchLimits {
            max_document_bytes: 10,
            ..SpecPatchLimits::default()
        };
        let error = apply_limited(&minimal(), &["."], tiny_bytes)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("input exceeds the per-stage document size"),
            "{error}"
        );

        // Tiny depth limit: a patch whose output nests one level too deep.
        let tiny_depth = SpecPatchLimits {
            max_document_depth: 2,
            ..SpecPatchLimits::default()
        };
        let root = json!({"swagger": "2.0", "paths": {}});
        let error = apply_limited(&root, &[".deep = {\"in\": {\"deeper\": 1}}"], tiny_depth)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("output exceeds the per-stage document depth"),
            "{error}"
        );
        assert!(error.contains("depth 4; limit 2"), "{error}");
    }

    #[test]
    fn document_size_limit_bounds_a_growing_patch() {
        harnx_core::require_nextest();
        let limits = SpecPatchLimits {
            max_document_bytes: 1024,
            ..SpecPatchLimits::default()
        };
        let error = apply_limited(&minimal(), &[".big = [range(0; 2000)]"], limits)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("output exceeds the per-stage document size"),
            "{error}"
        );
    }

    #[test]
    fn broken_patched_document_fails_revalidation() {
        harnx_core::require_nextest();
        let document = document(minimal());
        let error = apply_spec_patches(
            &document,
            &[".paths = 1".to_string()],
            SpecPatchLimits::default(),
        )
        .unwrap_err()
        .to_string();
        // Re-validation of a patched document is a sanitized patch
        // failure — index and category only, no document echo.
        assert!(error.contains("spec patch failed"), "{error}");
        assert!(error.contains("patch 1 of 1"), "{error}");
        assert!(
            error.contains("not a structurally valid specification"),
            "{error}"
        );
    }

    #[test]
    fn validate_compiles_without_a_document() {
        harnx_core::require_nextest();
        let owned = vec![".".to_string(), ".info.title |= ascii_upcase".to_string()];
        validate_spec_patches(&owned, SpecPatchLimits::default()).expect("valid patches");
        let broken = vec![".a = ".to_string()];
        assert!(validate_spec_patches(&broken, SpecPatchLimits::default()).is_err());
        let host = vec!["now".to_string()];
        assert!(validate_spec_patches(&host, SpecPatchLimits::default()).is_err());
    }
}
