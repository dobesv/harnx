//! No failure's Display or Debug output contains input or expression text.

use crate::common::{compile, compile_limited, FLAG};
use harnx_jaq_patch::{Patch, PatchLimits};
use serde_json::json;

const SECRET: &str = "s3cr3t-sentinel-7f1c";

fn assert_clean(what: &str, rendered: &[String]) {
    for text in rendered {
        assert!(!text.contains(SECRET), "{what}: {text}");
        assert!(!text.contains("sentinel"), "{what}: {text}");
    }
}

fn renders<E: std::fmt::Display + std::fmt::Debug>(error: &E) -> Vec<String> {
    vec![
        error.to_string(),
        format!("{error:?}"),
        format!("{error:#?}"),
    ]
}

#[test]
fn compile_failures_do_not_echo_the_expression() {
    for expression in [
        format!(".a = \"{SECRET}\" |"),
        SECRET.to_string(),
        format!("${SECRET}"),
        format!(".a = env.{SECRET}"),
        format!("import \"{SECRET}\" as m; ."),
        format!("import \"{SECRET}.json\" as $d; ."),
        format!(".a = \"{SECRET}{}\"", "x".repeat(5000)),
    ] {
        let error = compile(&[&expression]).unwrap_err();
        assert_clean(&expression, &renders(&error));
    }
}

#[test]
fn runtime_failures_do_not_echo_input_or_expression() {
    let input = json!({"secret": SECRET, "list": [SECRET, SECRET]});
    for expression in [
        format!("error(\"{SECRET}\")"),
        "error(.secret)".to_string(),
        "error".to_string(),
        ".secret | error".to_string(),
        ".secret + 1".to_string(),
        ".secret.field".to_string(),
        ".secret | tonumber".to_string(),
        ".list[]".to_string(),
        format!("if .secret == \"{SECRET}\" then empty else . end"),
        format!(".x = \"{SECRET}\" | ., error(.x)"),
        ".secret | fromjson".to_string(),
        format!(".x = \"{SECRET}\" | nan"),
    ] {
        let error = compile(&[&expression])
            .unwrap()
            .apply(input.clone())
            .unwrap_err();
        assert_clean(&expression, &renders(&error));
    }
}

#[test]
fn limit_failures_do_not_echo_input() {
    let limits = PatchLimits {
        max_document_bytes: 64,
        max_document_depth: 3,
        ..PatchLimits::default()
    };
    let big = json!({"secret": SECRET.repeat(10)});
    let error = compile_limited(&["."], limits)
        .unwrap()
        .apply(big)
        .unwrap_err();
    assert_clean("input size", &renders(&error));
    let deep = json!({"a": {"b": {"c": [SECRET]}}});
    let error = compile_limited(&["."], limits)
        .unwrap()
        .apply(deep)
        .unwrap_err();
    assert_clean("input depth", &renders(&error));
    let error = compile_limited(&[&format!(".s = \"{SECRET}\" * 10")], limits)
        .unwrap()
        .apply(json!({}))
        .unwrap_err();
    assert_clean("output size", &renders(&error));
}

#[test]
fn compiled_values_do_not_debug_their_expression() {
    let expression = format!(".a = \"{SECRET}\"");
    let pipeline = compile(&[&expression]).unwrap();
    let debugged = format!("{pipeline:?}");
    assert!(debugged.contains(FLAG), "{debugged}");
    assert_clean("pipeline debug", &[debugged, format!("{pipeline:#?}")]);
    let patch = Patch::compile(&expression, &PatchLimits::default()).unwrap();
    assert_clean(
        "patch debug",
        &[format!("{patch:?}"), format!("{patch:#?}")],
    );
}
