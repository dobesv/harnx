//! Pipeline order, identity and output cardinality.

use crate::common::{apply, compile, FLAG};
use harnx_jaq_patch::{PatchPipeline, RunFailure, StageFailure};
use serde_json::json;

#[test]
fn stages_run_in_order_and_feed_each_other() {
    let output = apply(
        &[".a = 1", ".b = .a + 1", ".c = [.a, .b]"],
        json!({"keep": true}),
    )
    .unwrap();
    assert_eq!(output, json!({"keep": true, "a": 1, "b": 2, "c": [1, 2]}));

    // Reversing the order changes the result, so order is observable.
    let output = apply(&[".b = .a", ".a = 5"], json!({"a": 1})).unwrap();
    assert_eq!(output, json!({"a": 5, "b": 1}));
}

#[test]
fn no_expressions_is_identity_without_round_trip() {
    let pipeline = compile(&[]).unwrap();
    assert!(pipeline.is_empty());
    assert_eq!(pipeline.len(), 0);
    assert_eq!(pipeline.flag(), FLAG);
    // Deeper than the default depth limit: any check or round trip on the
    // value would reject it, so passing proves the value is returned as is.
    let mut deep = json!("leaf");
    for _ in 0..300 {
        deep = json!([deep]);
    }
    assert_eq!(pipeline.apply(deep.clone()).unwrap(), deep);
    assert_eq!(
        PatchPipeline::empty(FLAG).apply(deep.clone()).unwrap(),
        deep
    );
}

#[test]
fn any_json_value_can_flow_through() {
    assert_eq!(apply(&[". + 1"], json!(1)).unwrap(), json!(2));
    assert_eq!(
        apply(&["[.[] | ascii_upcase]"], json!(["a"])).unwrap(),
        json!(["A"])
    );
    assert_eq!(apply(&["null"], json!({"a": 1})).unwrap(), json!(null));
}

#[test]
fn key_order_survives_patching() {
    let output = apply(
        &[".zeta = 9", ".new = true"],
        json!({"zeta": 1, "alpha": 2}),
    )
    .unwrap();
    let keys: Vec<&String> = output.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["zeta", "alpha", "new"]);
}

#[test]
fn empty_and_multiple_outputs_are_rejected() {
    for (expressions, index, failure) in [
        (vec!["empty"], 1, RunFailure::NoOutput),
        (vec![".", "empty"], 2, RunFailure::NoOutput),
        (vec!["., ."], 1, RunFailure::MultipleOutputs),
        (vec![".[]"], 1, RunFailure::MultipleOutputs),
        (vec!["range(0; infinite)"], 1, RunFailure::MultipleOutputs),
        (vec!["error(\"x\")"], 1, RunFailure::Runtime),
        (vec!["., error(\"late\")"], 1, RunFailure::Runtime),
        (vec![".c = \"s\"", ".c | .[0]"], 2, RunFailure::Runtime),
        (vec!["nan"], 1, RunFailure::NotValidJson),
    ] {
        let error = apply(&expressions, json!({"a": 1, "b": 2})).unwrap_err();
        assert_eq!(error.flag, FLAG, "{expressions:?}");
        assert_eq!(error.index, index, "{expressions:?}");
        assert_eq!(error.total, expressions.len(), "{expressions:?}");
        assert_eq!(error.failure, StageFailure::Run(failure), "{expressions:?}");
    }
}

#[test]
fn errors_render_flag_index_and_kind() {
    let error = apply(&[".", "empty"], json!({})).unwrap_err();
    assert_eq!(
        error.to_string(),
        "--test-patch patch 2 of 2 produced no output; expected exactly one value"
    );
}

#[test]
fn full_jaq_transforms_remain_available() {
    let output = apply(
        &[
            ".list |= sort",
            ".extra = {\"a\": 1} | .extra |= with_entries(.value += 1)",
            ".names = ([.list[] | tostring] | join(\",\"))",
            ".tools |= map(if .schema.properties.subId then del(.schema.properties.subId) \
             | .schema.required |= ((. // []) - [\"subId\"]) else . end)",
        ],
        json!({
            "list": [3, 1, 2],
            "tools": [
                {"schema": {"properties": {"subId": {}, "q": {}}, "required": ["subId", "q"]}},
                {"schema": {"properties": {"subId": {}}}},
                {"schema": {"properties": {}}}
            ]
        }),
    )
    .unwrap();
    assert_eq!(output["list"], json!([1, 2, 3]));
    assert_eq!(output["extra"], json!({"a": 2}));
    assert_eq!(output["names"], json!("1,2,3"));
    assert_eq!(
        output["tools"],
        json!([
            {"schema": {"properties": {"q": {}}, "required": ["q"]}},
            {"schema": {"properties": {}, "required": []}},
            {"schema": {"properties": {}}}
        ])
    );
}

#[test]
fn pipeline_is_shareable_across_threads() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<PatchPipeline>();
    let pipeline = std::sync::Arc::new(compile(&[".n += 1"]).unwrap());
    let handles: Vec<_> = (0..4)
        .map(|n| {
            let pipeline = pipeline.clone();
            std::thread::spawn(move || pipeline.apply(json!({"n": n})).unwrap())
        })
        .collect();
    for (n, handle) in handles.into_iter().enumerate() {
        assert_eq!(handle.join().unwrap(), json!({"n": n + 1}));
    }
}
