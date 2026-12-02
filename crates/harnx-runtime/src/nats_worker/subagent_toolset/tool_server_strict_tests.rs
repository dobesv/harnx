//! Whole-schema strict-mode guards for the built-in fetch and bash tool
//! servers. harnx-runtime launches those servers by path and doesn't link
//! their crates, so the specs come from each binary's `--list-tools` output
//! and go through the real Responses request path.

use std::path::PathBuf;
use std::process::Command;

use serde_json::{json, Value};

use super::policy_tests::{request_data, responses_request_body};
use super::ToolSpec;

/// The tools advertised by the workspace binary `package`, built on demand
/// when the test binary runs without a prior workspace build. An existing
/// binary is used as is, so run `cargo build --workspace` first after changing
/// a server's schema.
fn listed_tools(package: &str, extra_args: &[&str]) -> Vec<ToolSpec> {
    let exe = std::env::current_exe().unwrap();
    let path = harnx_core::bin_dir_of_exe(&exe).join(if cfg!(windows) {
        format!("{package}.exe")
    } else {
        package.to_string()
    });
    if !path.is_file() {
        let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .unwrap()
            .to_path_buf();
        let status = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
            .args(["build", "-p", package])
            .current_dir(workspace)
            .status()
            .unwrap();
        assert!(status.success(), "building {package} failed");
    }
    let output = Command::new(&path)
        .args(extra_args)
        .args(["--list-tools", "--format", "json"])
        .output()
        .unwrap_or_else(|error| panic!("run {}: {error}", path.display()));
    assert!(
        output.status.success(),
        "{package} --list-tools failed ({}): {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let listing: Value = serde_json::from_slice(&output.stdout).unwrap();
    serde_json::from_value(listing["tools"].clone()).unwrap()
}

/// The `parameters` the Responses API receives for `spec` under `wire_name`,
/// after asserting the tool goes out strict.
async fn strict_wire_parameters(mut spec: ToolSpec, wire_name: String) -> Value {
    spec.name = wire_name;
    let parameters =
        harnx_core::tool::JsonSchema::from_tool_schema(spec.input_schema.clone()).unwrap();
    let body = responses_request_body(request_data(&spec, parameters)).await;
    let tool = &body["tools"][0];
    assert_eq!(tool["strict"], true, "{} must be sent strict", spec.name);
    tool["parameters"].clone()
}

fn assert_closed_name_value_list(list: &Value, tool: &str) {
    assert_eq!(list["type"], json!(["array", "null"]), "{tool}: {list}");
    assert_eq!(list["items"]["type"], "object", "{tool}");
    assert_eq!(
        list["items"]["required"],
        json!(["name", "value"]),
        "{tool}"
    );
    assert_eq!(list["items"]["additionalProperties"], false, "{tool}");
}

#[tokio::test]
async fn fetch_tool_schemas_are_sent_strict() {
    let tools = listed_tools("harnx-fetch-tools", &[]);
    assert_eq!(tools.len(), 6);
    for spec in tools {
        let name = spec.name.clone();
        let parameters = strict_wire_parameters(spec, format!("fetch_{name}")).await;
        assert_closed_name_value_list(&parameters["properties"]["headers"], &name);
    }
}

#[tokio::test]
async fn bash_exec_and_spawn_schemas_are_sent_strict() {
    // `cargo build -p harnx-bash-tools` doesn't build the sandbox helper, and
    // without it the server refuses to start unless told not to sandbox.
    let tools = listed_tools("harnx-bash-tools", &["--no-sandbox"]);
    for name in ["exec", "spawn"] {
        let spec = tools
            .iter()
            .find(|spec| spec.name == name)
            .unwrap_or_else(|| panic!("harnx-bash-tools lists no `{name}`"))
            .clone();
        let parameters = strict_wire_parameters(spec, format!("bash_{name}")).await;
        assert_closed_name_value_list(&parameters["properties"]["env"], name);
    }
}
