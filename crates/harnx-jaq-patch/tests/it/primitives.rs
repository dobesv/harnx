//! The single-stage building blocks used by callers with their own policy.

use harnx_jaq_patch::{
    check_document, check_expression_size, check_patch_count, CompileFailure, DocumentFailure,
    Patch, PatchLimits, RunFailure, StageFailure, TooManyPatches,
};
use serde_json::json;

#[test]
fn patch_compiles_and_runs_one_stage() {
    let limits = PatchLimits::default();
    let patch = Patch::compile(".a += 1", &limits).unwrap();
    assert_eq!(patch.run(json!({"a": 1})).unwrap(), json!({"a": 2}));
    assert_eq!(patch.run(json!({"a": 2})).unwrap(), json!({"a": 3}));
    let patch = Patch::compile("empty", &limits).unwrap();
    assert_eq!(
        patch.run(json!({})).unwrap_err(),
        StageFailure::Run(RunFailure::NoOutput)
    );
    assert_eq!(
        Patch::compile("env", &limits).unwrap_err(),
        CompileFailure::Invalid
    );
}

#[test]
fn checks_report_numbers_only() {
    let limits = PatchLimits {
        max_patch_count: 1,
        max_expression_bytes: 3,
        max_document_bytes: 4,
        max_document_depth: 1,
    };
    assert_eq!(
        check_patch_count(2, &limits),
        Err(TooManyPatches { count: 2, limit: 1 })
    );
    assert!(check_patch_count(1, &limits).is_ok());
    assert_eq!(
        check_expression_size(".a=1", &limits),
        Err(CompileFailure::TooLarge { bytes: 4, limit: 3 })
    );
    assert_eq!(
        Patch::compile(".a=1", &limits).unwrap_err(),
        CompileFailure::TooLarge { bytes: 4, limit: 3 }
    );
    assert_eq!(
        check_document(&json!("abcd"), &limits),
        Err(DocumentFailure::TooLarge { bytes: 6, limit: 4 })
    );
    assert_eq!(
        check_document(&json!([]), &limits),
        Ok(()),
        "an empty array is depth 1"
    );
    assert_eq!(
        check_document(&json!([1]), &limits),
        Err(DocumentFailure::TooDeep { depth: 2, limit: 1 })
    );
}

#[test]
fn patch_run_bounds_output_depth_by_the_compile_limits() {
    let limits = PatchLimits {
        max_document_depth: 3,
        ..PatchLimits::default()
    };
    let patch = Patch::compile("[[.]]", &limits).unwrap();
    assert_eq!(patch.run(json!(1)).unwrap(), json!([[1]]));
    assert_eq!(
        patch.run(json!([1])).unwrap_err(),
        StageFailure::Output(DocumentFailure::TooDeep { depth: 4, limit: 3 })
    );
}
