//! Count, expression size, document size and depth limits.

use crate::common::{compile, compile_limited, FLAG};
use harnx_jaq_patch::{
    CompileFailure, DocumentFailure, PatchLimits, PipelineCompileError, RunFailure, StageFailure,
    TooManyPatches, MAX_PATCH_COUNT, MAX_PATCH_DOCUMENT_BYTES, MAX_PATCH_DOCUMENT_DEPTH,
    MAX_PATCH_EXPRESSION_BYTES,
};
use serde_json::{json, Value};

#[test]
fn defaults_match_the_spec_patch_limits() {
    let limits = PatchLimits::default();
    assert_eq!(limits.max_patch_count, MAX_PATCH_COUNT);
    assert_eq!(MAX_PATCH_COUNT, 32);
    assert_eq!(limits.max_expression_bytes, MAX_PATCH_EXPRESSION_BYTES);
    assert_eq!(MAX_PATCH_EXPRESSION_BYTES, 4096);
    assert_eq!(limits.max_document_bytes, MAX_PATCH_DOCUMENT_BYTES);
    assert_eq!(MAX_PATCH_DOCUMENT_BYTES, 8 * 1024 * 1024);
    assert_eq!(limits.max_document_depth, MAX_PATCH_DOCUMENT_DEPTH);
    assert_eq!(MAX_PATCH_DOCUMENT_DEPTH, 128);
}

#[test]
fn count_limit() {
    compile(&["."; 32]).expect("32 patches are allowed");
    let error = compile(&["."; 33]).unwrap_err();
    assert_eq!(
        error,
        PipelineCompileError::TooMany {
            flag: FLAG,
            failure: TooManyPatches {
                count: 33,
                limit: 32
            },
        }
    );
    assert_eq!(
        error.to_string(),
        "--test-patch: too many patches (33; limit 32)"
    );
}

#[test]
fn expression_size_limit() {
    let at_limit = format!(".a = {}1", " ".repeat(4096 - 6));
    assert_eq!(at_limit.len(), 4096);
    compile(&[&at_limit]).expect("an expression at the limit compiles");
    let over = format!("{at_limit} ");
    let error = compile(&[".", &over]).unwrap_err();
    assert_eq!(
        error,
        PipelineCompileError::Stage {
            flag: FLAG,
            index: 2,
            total: 2,
            failure: CompileFailure::TooLarge {
                bytes: 4097,
                limit: 4096
            },
        }
    );
    assert_eq!(
        error.to_string(),
        "--test-patch patch 2 of 2 exceeds the expression size limit (4097 bytes; limit 4096 bytes)"
    );
}

fn tiny(bytes: usize, depth: usize) -> PatchLimits {
    PatchLimits {
        max_document_bytes: bytes,
        max_document_depth: depth,
        ..PatchLimits::default()
    }
}

#[test]
fn input_size_limit() {
    let pipeline = compile_limited(&["."], tiny(10, 128)).unwrap();
    // `{"a":"12345"}` is 13 bytes.
    let error = pipeline.apply(json!({"a": "12345"})).unwrap_err();
    assert_eq!(error.index, 1);
    assert_eq!(
        error.failure,
        StageFailure::Input(DocumentFailure::TooLarge {
            bytes: 13,
            limit: 10
        })
    );
    assert!(error
        .to_string()
        .contains("input exceeds the per-stage document size limit"));
    // Exactly at the limit passes.
    assert!(pipeline.apply(json!({"a": "12"})).is_ok());
}

#[test]
fn output_size_limit_bounds_a_growing_patch() {
    let pipeline = compile_limited(&[".", ".big = [range(0; 2000)]"], tiny(1024, 128)).unwrap();
    let error = pipeline.apply(json!({})).unwrap_err();
    assert_eq!(error.index, 2);
    assert!(matches!(
        error.failure,
        StageFailure::Output(DocumentFailure::TooLarge { limit: 1024, .. })
    ));
    assert!(error
        .to_string()
        .contains("output exceeds the per-stage document size limit"));
}

#[test]
fn input_depth_limit() {
    let pipeline = compile_limited(&["."], tiny(1024, 2)).unwrap();
    let error = pipeline.apply(json!({"a": {"b": 1}})).unwrap_err();
    assert_eq!(
        error.failure,
        StageFailure::Input(DocumentFailure::TooDeep { depth: 3, limit: 2 })
    );
    assert!(pipeline.apply(json!({"a": 1})).is_ok());
}

#[test]
fn output_depth_limit() {
    let pipeline = compile_limited(&[".deep = {\"in\": {\"deeper\": 1}}"], tiny(1024, 2)).unwrap();
    let error = pipeline.apply(json!({})).unwrap_err();
    assert_eq!(
        error.failure,
        StageFailure::Output(DocumentFailure::TooDeep { depth: 4, limit: 2 })
    );
    assert!(error.to_string().contains("(depth 4; limit 2)"));
}

#[test]
fn default_depth_limit_rejects_deep_input() {
    let mut deep = json!(1);
    for _ in 0..200 {
        deep = Value::Array(vec![deep]);
    }
    let error = compile(&["."]).unwrap().apply(deep).unwrap_err();
    assert!(matches!(
        error.failure,
        StageFailure::Input(DocumentFailure::TooDeep { limit: 128, .. })
    ));
}

/// Arrays nested `depth` levels deep, innermost empty.
fn nested_arrays(depth: usize) -> Value {
    (1..depth).fold(json!([]), |inner, _| Value::Array(vec![inner]))
}

/// serde_json caps recursion at 128 levels when parsing; an output exactly
/// at the patch depth limit must still convert, and one level more must
/// fail as a depth failure, not as invalid JSON.
#[test]
fn output_at_the_default_depth_limit_converts() {
    // 127 wraps around `[]` is 128 nested arrays: document depth 128.
    let at_limit = compile(&["reduce range(127) as $i ([]; [.])"])
        .unwrap()
        .apply(json!({}))
        .expect("an output at the depth limit passes");
    assert_eq!(at_limit, nested_arrays(128));

    let error = compile(&["reduce range(128) as $i ([]; [.])"])
        .unwrap()
        .apply(json!({}))
        .unwrap_err();
    assert_eq!(
        error.failure,
        StageFailure::Output(DocumentFailure::TooDeep {
            depth: 129,
            limit: MAX_PATCH_DOCUMENT_DEPTH
        })
    );
}

#[test]
fn input_at_the_default_depth_limit_passes_through() {
    let at_limit = nested_arrays(128);
    let output = compile(&["."]).unwrap().apply(at_limit.clone()).unwrap();
    assert_eq!(output, at_limit);
}

/// A patch can build nesting far deeper than its input from shallow data.
/// The output depth is checked on jaq's value without recursion, so this
/// fails as a depth failure instead of overflowing the stack while the
/// value is converted, measured or dropped.
#[test]
fn patch_built_deep_output_is_rejected_without_recursion() {
    let error = compile(&["reduce range(.n) as $i (0; [.])"])
        .unwrap()
        .apply(json!({"n": 1_000_000}))
        .unwrap_err();
    assert_eq!(error.index, 1);
    assert_eq!(
        error.failure,
        StageFailure::Output(DocumentFailure::TooDeep {
            depth: 1_000_001,
            limit: MAX_PATCH_DOCUMENT_DEPTH
        })
    );

    // A deep second output or a deep first output followed by an error is
    // freed the same way.
    for expression in [
        "(reduce range(.n) as $i (0; [.])), 1",
        "1, (reduce range(.n) as $i (0; [.]))",
        "(reduce range(.n) as $i (0; [.])), error(\"late\")",
        // `foreach` keeps its accumulator, an alias of the deep second
        // output, inside the output iterator. The iterator has to go first
        // so the flat drop of that output owns the only reference.
        "1, (foreach (1, 2) as $x (reduce range(.n) as $i (0; [.]); .))",
        "foreach (1, 2) as $x (reduce range(.n) as $i (0; [.]); .)",
    ] {
        let error = compile(&[expression])
            .unwrap()
            .apply(json!({"n": 1_000_000}))
            .unwrap_err();
        assert!(
            matches!(
                error.failure,
                StageFailure::Run(RunFailure::MultipleOutputs | RunFailure::Runtime)
            ),
            "{expression}: {error}"
        );
    }
}

#[test]
fn deep_object_keys_count_toward_output_depth() {
    // Non-string keys fail conversion anyway, but only after the depth check
    // has bounded the walk over them.
    let error = compile(&["{(reduce range(.n) as $i (0; [.])): 1}"])
        .unwrap()
        .apply(json!({"n": 1_000}))
        .unwrap_err();
    assert_eq!(
        error.failure,
        StageFailure::Output(DocumentFailure::TooDeep {
            depth: 1_002,
            limit: MAX_PATCH_DOCUMENT_DEPTH
        })
    );
}

#[test]
fn a_breach_in_an_early_stage_fails_even_if_a_later_stage_would_shrink_it() {
    let error = compile_limited(&[".big = [range(0; 2000)]", "del(.big)"], tiny(1024, 128))
        .unwrap()
        .apply(json!({}))
        .unwrap_err();
    assert_eq!(error.index, 1);
    assert!(matches!(
        error.failure,
        StageFailure::Output(DocumentFailure::TooLarge { limit: 1024, .. })
    ));

    let error = compile_limited(&[".deep = [[1]]", "del(.deep)"], tiny(1024, 2))
        .unwrap()
        .apply(json!({}))
        .unwrap_err();
    assert_eq!(error.index, 1);
    assert_eq!(
        error.failure,
        StageFailure::Output(DocumentFailure::TooDeep { depth: 4, limit: 2 })
    );
}
