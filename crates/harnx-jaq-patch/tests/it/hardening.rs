//! Host-effect builtins, globals and imports fail to compile.

use crate::common::{compile, FLAG};
use harnx_jaq_patch::{CompileFailure, PipelineCompileError};

fn assert_rejected(expression: &str) {
    let error = compile(&[".", expression]).expect_err(expression);
    assert_eq!(
        error,
        PipelineCompileError::Stage {
            flag: FLAG,
            index: 2,
            total: 2,
            failure: CompileFailure::Invalid,
        },
        "{expression:?}"
    );
    let rendered = error.to_string();
    assert_eq!(rendered, "--test-patch patch 2 of 2 did not compile");
}

#[test]
fn host_effect_builtins_fail_to_compile() {
    for expression in [
        "halt",
        "halt(0)",
        "halt_error",
        "halt_error(1)",
        "\"bye\" | halt_error",
        "env",
        "env.PATH",
        ".x = env.HOME",
        "$ENV",
        "$ENV.PATH",
        "input",
        "inputs",
        "[inputs]",
        "debug",
        "debug(.a)",
        "debug(\"msg\")",
        "stderr",
        "debug_empty",
        "stderr_empty",
        "now",
        "localtime",
        "strflocaltime(\"%Y\")",
        "\"2024-01-02\" | strptime(\"%Y-%m-%d\")",
    ] {
        assert_rejected(expression);
    }
}

#[test]
fn undeclared_variables_fail_to_compile() {
    for expression in ["$undeclared", "$tool", "$__prog_args", ".a = $x"] {
        assert_rejected(expression);
    }
}

#[test]
fn module_and_data_imports_are_rejected() {
    for expression in [
        "import \"helper\" as helper; .",
        "include \"sibling\"; .",
        "import \"data.json\" as $data; .",
        "import \"/etc/passwd\" as $data; $data",
    ] {
        assert_rejected(expression);
    }
}

#[test]
fn malformed_expressions_fail_to_compile() {
    for expression in [".a = ", "if", "{", "map(", ".[\"x\""] {
        assert_rejected(expression);
    }
}

#[test]
fn compile_reports_the_first_failing_index() {
    let error = compile(&[".", ".", "nope_fn", "env"]).unwrap_err();
    assert_eq!(
        error.to_string(),
        "--test-patch patch 3 of 4 did not compile"
    );
}
