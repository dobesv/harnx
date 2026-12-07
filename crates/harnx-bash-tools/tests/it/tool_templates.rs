//! The NATS toolset path and the MCP path must advertise command templates identically.
mod output;

use harnx_bash_tools::server::BashServer;
use harnx_bash_tools::{discover_tool_templates, BashToolset};
use harnx_sandbox_common::SandboxConfig;
use harnx_tool_allow::ResolvedAllowlist;
use harnx_toolset::{ToolInvokeError, Toolset};
use rmcp::handler::client::ClientHandler;
use rmcp::model::{
    CallToolRequestParams, ClientCapabilities, Implementation, InitializeRequestParams,
};
use rmcp::service::{serve_client, serve_server};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::duplex;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Default)]
struct TemplateClientHandler;

impl ClientHandler for TemplateClientHandler {
    fn get_info(&self) -> InitializeRequestParams {
        InitializeRequestParams::new(
            ClientCapabilities::default(),
            Implementation::new("test", "0.1"),
        )
    }
}

fn sandbox_config() -> SandboxConfig {
    SandboxConfig {
        enabled: false,
        allowlist: Arc::new(ResolvedAllowlist::new()),
        extra_env_passthrough: vec![],
        env_overrides: vec![],
        sandbox_run_path: PathBuf::from("harnx-sandbox-exec"),
    }
}

fn sandbox_config_for(root: &Path) -> SandboxConfig {
    let mut allowlist = ResolvedAllowlist::new();
    allowlist.insert_rwx(root);
    SandboxConfig {
        allowlist: Arc::new(allowlist),
        ..sandbox_config()
    }
}

#[cfg(unix)]
fn review_template_json(result: &Value) -> Value {
    assert_eq!(result["structuredContent"]["exit_code"], 0, "{result}");
    serde_json::from_str(
        result["structuredContent"]["stdout"]
            .as_str()
            .expect("stdout"),
    )
    .expect("review JSON")
}

#[cfg(unix)]
#[tokio::test]
// qual:allow(unsafe) reason: "nextest isolates package env setup before template grant expansion and task spawning"
async fn shipped_review_templates_bind_inputs_and_return_json() {
    harnx_core::require_nextest();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let root = root.canonicalize().expect("workspace root");
    let package = root.join("packages/pantheon");
    // SAFETY: nextest isolates this current-thread test, before any tasks spawn.
    unsafe { std::env::set_var("HARNX_PACKAGE_DIR", &package) };
    let templates = discover_tool_templates(Some(&package), &[], &[]).expect("shipped templates");
    let mut config = sandbox_config_for(&root);
    config.env_overrides = vec![(
        "HARNX_PACKAGE_DIR".into(),
        package.to_string_lossy().into_owned(),
    )];
    let toolset = BashToolset::new(config, templates).await.expect("toolset");
    let result = super::script_results::call(
        &toolset,
        "review_snapshot",
        json!({"worktree": root, "base": "HEAD", "include_worktree": false}),
        true,
    )
    .await;
    let snapshot = review_template_json(&result);
    assert_eq!(snapshot["include_worktree"], false);
    assert_eq!(snapshot["files"], json!([]));
    let mut data = json!({"snapshot": snapshot, "metadata": "$(false) `false` ' \""});
    for tool in ["review_plan", "review_validate"] {
        let result =
            super::script_results::call(&toolset, tool, json!({"data": data.to_string()}), true)
                .await;
        let parsed = review_template_json(&result);
        let input = tempfile::NamedTempFile::new().expect("review input file");
        std::fs::write(input.path(), data.to_string()).expect("write complete input");
        let result =
            super::script_results::call(&toolset, tool, json!({"data_file": input.path()}), true)
                .await;
        assert_eq!(review_template_json(&result), parsed);
        if tool == "review_plan" {
            assert_eq!(parsed["groups"], json!([]));
            data["plan"] = parsed;
            data["assignments"] = json!([]);
            data["results"] = json!([]);
        } else {
            assert_eq!(parsed["state"], "complete");
        }
    }
    review_record_works_from_note_bodies(&toolset, &data["snapshot"]).await;
    large_review_plan_can_be_retrieved(&toolset).await;
    toolset.cleanup_log_dir().await.expect("cleanup logs");
}

/// `review_record` backs the review script tools: it takes plan note bodies
/// from a file and returns the notes to save.
#[cfg(unix)]
async fn review_record_works_from_note_bodies(toolset: &BashToolset, snapshot: &Value) {
    let input = tempfile::NamedTempFile::new().expect("record input file");
    let mut notes = json!({"review-snapshot": snapshot.to_string()});
    let write = |notes: &Value| {
        std::fs::write(input.path(), json!({"notes": notes}).to_string()).expect("write notes")
    };
    write(&notes);
    let call = |action: &str| {
        super::script_results::call(
            toolset,
            "review_record",
            json!({"action": action, "data_file": input.path()}),
            true,
        )
    };
    let planned = review_template_json(&call("plan").await);
    assert_eq!(planned["summary"]["groups"], json!([]));
    assert_eq!(planned["notes"][0]["id"], "review-plan");
    notes["review-plan"] = planned["notes"][0]["body"].clone();
    notes["review-assignments"] = json!("[]");
    write(&notes);
    let validated = review_template_json(&call("validate").await);
    assert_eq!(validated["summary"]["state"], "complete");
    assert_eq!(
        validated["summary"]["notes_saved"],
        json!(["compiled-findings", "invalid-results"])
    );
}

#[cfg(unix)]
async fn large_review_plan_can_be_retrieved(toolset: &BashToolset) {
    let directory = tempfile::tempdir().expect("review fixture");
    let root = directory.path();
    gix::init(root).expect("git init");
    let policy = "Policy.\n".repeat(6500);
    for name in ["a", "b", "c"] {
        let module = root.join(name);
        std::fs::create_dir(&module).expect("module");
        std::fs::write(module.join("AGENTS.md"), &policy).expect("scoped guidance");
        std::fs::write(module.join("code.py"), "return 1\n").expect("base source");
    }
    for args in [
        vec!["add", "."],
        vec![
            "-c",
            "user.name=Review test",
            "-c",
            "user.email=review@example.invalid",
            "commit",
            "-qm",
            "base",
        ],
    ] {
        let output = std::process::Command::new("git")
            .args(&args)
            .current_dir(root)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .expect("git fixture");
        assert!(
            output.status.success(),
            "{:?}: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
    }
    for name in ["a", "b", "c"] {
        std::fs::write(root.join(name).join("code.py"), "return 2\n").expect("changed source");
    }
    let result = super::script_results::call(
        toolset,
        "review_snapshot",
        json!({"worktree": root, "base": "HEAD"}),
        true,
    )
    .await;
    let data = json!({"snapshot": review_template_json(&result)}).to_string();
    let cut =
        super::script_results::call(toolset, "review_plan", json!({"data": data}), true).await;
    assert_eq!(cut["structuredContent"]["exit_code"], 0);
    assert!(cut["structuredContent"]["notes"]
        .as_array()
        .expect("notes")
        .iter()
        .any(|note| note
            .as_str()
            .is_some_and(|text| text.starts_with("stdout cut at"))));
    assert!(serde_json::from_str::<Value>(
        cut["structuredContent"]["stdout"].as_str().expect("stdout")
    )
    .is_err());
    let recovered = super::script_results::call(
        toolset,
        "review_plan",
        json!({"data": data, "max_output_bytes": 1_000_000}),
        true,
    )
    .await;
    let plan = review_template_json(&recovered);
    assert_eq!(plan["files"].as_array().expect("files").len(), 3);
    assert_eq!(plan["groups"].as_array().expect("groups").len(), 3);
    assert_eq!(plan["deferred"], json!([]));
    let policies: Vec<_> = plan["sources"]
        .as_array()
        .expect("sources")
        .iter()
        .filter(|source| source["kind"] == "instructions")
        .collect();
    assert_eq!(policies.len(), 3);
    assert!(policies.iter().all(|source| source["text"] == policy));
}

fn write_template(path: &Path, name: &str, extra: &str, script: &str) {
    std::fs::write(
        path,
        format!(
            "name: {name}\ndescription: Test {name}\n{extra}sandbox:\n  enabled: false\nscript: |\n  {script}\n"
        ),
    )
    .expect("write template");
}

/// Call templates, schemas and descriptions advertised over MCP `list_tools`.
async fn mcp_tools(server: BashServer) -> HashMap<String, (String, Value, String)> {
    let (client_transport, server_transport) = duplex(65_536);
    let (server_service, client_service) = tokio::join!(
        serve_server(server, server_transport),
        serve_client(TemplateClientHandler, client_transport)
    );
    let _server_service = server_service.expect("serve bash MCP server");
    let client_service = client_service.expect("serve MCP client");
    let peer = client_service.peer().clone();
    let _client_task = tokio::spawn(async move {
        let _ = client_service.waiting().await;
    });

    peer.list_tools(Default::default())
        .await
        .expect("list tools")
        .tools
        .iter()
        .map(|tool| {
            let template = tool
                .meta
                .as_ref()
                .and_then(|meta| meta.0.get("call_template"))
                .and_then(Value::as_str)
                .unwrap_or_else(|| panic!("tool '{}' has no call_template", tool.name));
            (
                tool.name.to_string(),
                (
                    template.to_string(),
                    Value::Object((*tool.input_schema).clone()),
                    tool.description.as_deref().unwrap_or_default().to_string(),
                ),
            )
        })
        .collect()
}

async fn mcp_call_template(
    server: BashServer,
    name: &str,
    arguments: Value,
) -> Result<Value, String> {
    let (client_transport, server_transport) = duplex(65_536);
    let (server_service, client_service) = tokio::join!(
        serve_server(server, server_transport),
        serve_client(TemplateClientHandler, client_transport)
    );
    let _server_service = server_service.map_err(|error| error.to_string())?;
    let client_service = client_service.map_err(|error| error.to_string())?;
    let peer = client_service.peer().clone();
    let _client_task = tokio::spawn(async move {
        let _ = client_service.waiting().await;
    });
    let arguments = arguments
        .as_object()
        .cloned()
        .ok_or_else(|| "test arguments must be an object".to_string())?;
    let result = peer
        .call_tool(CallToolRequestParams::new(name.to_string()).with_arguments(arguments))
        .await
        .map_err(|error| error.to_string())?;
    serde_json::to_value(result).map_err(|error| error.to_string())
}

#[tokio::test]
async fn bash_toolset_call_templates_match_mcp_handler() {
    let directory = tempfile::tempdir().expect("template directory");
    let template_path = directory.path().join("echo_num.yaml");
    write_template(
        &template_path,
        "echo_num",
        "parameters:\n  number: { type: integer, required: true }\n",
        "echo \"$NUMBER\"",
    );
    let templates =
        discover_tool_templates(None, &[template_path], &[]).expect("discover command template");
    let server = BashServer::new_with_templates(sandbox_config(), templates.clone())
        .expect("build MCP server");
    let advertised = mcp_tools(server).await;
    assert!(advertised.contains_key("echo_num"));

    let toolset = BashToolset::new(sandbox_config(), templates)
        .await
        .expect("build toolset");
    let specs = toolset.tools();
    assert_eq!(specs.len(), advertised.len());
    for spec in &specs {
        let meta = spec
            .meta
            .as_ref()
            .unwrap_or_else(|| panic!("tool '{}' spec has no meta", spec.name));
        let (call_template, input_schema, description) = advertised
            .get(&spec.name)
            .unwrap_or_else(|| panic!("tool '{}' missing from MCP handler", spec.name));
        assert_eq!(
            meta.get("call_template").and_then(Value::as_str),
            Some(call_template.as_str()),
            "call_template mismatch for tool '{}'",
            spec.name
        );
        assert_eq!(
            &spec.input_schema, input_schema,
            "input schema mismatch for tool '{}'",
            spec.name
        );
        assert_eq!(
            &spec.description, description,
            "description mismatch for tool '{}'",
            spec.name
        );
        assert!(
            !meta.contains_key("result_template"),
            "tool '{}' must not pin result_template",
            spec.name
        );
    }
    let _ = toolset.cleanup_log_dir().await;
}

#[tokio::test]
async fn direct_mcp_handler_invokes_template() {
    let directory = tempfile::tempdir().expect("template directory");
    let template_path = directory.path().join("echo_num.yaml");
    write_template(
        &template_path,
        "echo_num",
        "parameters:\n  number: { type: integer, required: true }\n",
        "echo \"$NUMBER\"",
    );
    let templates =
        discover_tool_templates(None, &[template_path], &[]).expect("discover command template");
    let server = BashServer::new_with_templates(sandbox_config_for(directory.path()), templates)
        .expect("build MCP server");

    let result = mcp_call_template(server, "echo_num", json!({ "number": 9 }))
        .await
        .expect("call template over direct MCP handler");
    assert!(
        result.to_string().contains("9"),
        "unexpected MCP result: {result}"
    );
}

#[tokio::test]
async fn template_tool_validates_then_runs_through_exec_pipeline() {
    let directory = tempfile::tempdir().expect("template directory");
    let marker = directory.path().join("ran.marker");
    let template_path = directory.path().join("echo_num.yaml");
    write_template(
        &template_path,
        "echo_num",
        &format!(
            "parameters:\n  number: {{ type: integer, required: true }}\nenv:\n  MARKER: {}\n",
            serde_json::to_string(&marker.to_string_lossy()).expect("quote marker path")
        ),
        "echo \"$NUMBER\"; touch \"$MARKER\"",
    );
    let templates =
        discover_tool_templates(None, &[template_path], &[]).expect("discover command template");
    let toolset = BashToolset::new(sandbox_config_for(directory.path()), templates)
        .await
        .expect("build toolset");

    let echo = toolset
        .tools()
        .into_iter()
        .find(|tool| tool.name == "echo_num")
        .expect("echo_num is registered");
    assert_eq!(
        echo.input_schema["properties"]["number"]["type"],
        json!("integer")
    );
    assert_eq!(
        echo.input_schema["properties"]["timeout_secs"]["minimum"],
        json!(1)
    );
    assert_eq!(echo.timeout_secs, Some(0));

    let result = toolset
        .invoke("echo_num", json!({ "number": 7 }), CancellationToken::new())
        .await
        .expect("valid template call");
    assert!(
        result.to_string().contains("7"),
        "unexpected result: {result}"
    );
    assert!(
        tokio::fs::try_exists(&marker).await.expect("query marker"),
        "valid invocation did not execute script"
    );

    tokio::fs::remove_file(&marker)
        .await
        .expect("remove marker");
    let error = toolset
        .invoke(
            "echo_num",
            json!({ "number": "x" }),
            CancellationToken::new(),
        )
        .await
        .expect_err("invalid template call must fail");
    assert!(matches!(error, ToolInvokeError::Recoverable(_)));
    assert!(
        error.to_string().contains("integer"),
        "unexpected error: {error}"
    );
    assert!(
        !tokio::fs::try_exists(&marker).await.expect("query marker"),
        "validation failure executed script"
    );
    let _ = toolset.cleanup_log_dir().await;
}

#[cfg(unix)]
#[tokio::test]
async fn template_timeout_is_adjustable_and_zero_is_rejected() {
    let directory = tempfile::tempdir().expect("template directory");
    let template_path = directory.path().join("slow.yaml");
    write_template(
        &template_path,
        "slow",
        "",
        "sleep \"$DELAY\"; printf finished",
    );
    let yaml = tokio::fs::read_to_string(&template_path)
        .await
        .expect("read generated template");
    let yaml = yaml.replace(
        "description: Test slow\n",
        "description: Test slow\nparameters:\n  delay: { type: number, required: true }\n",
    );
    tokio::fs::write(&template_path, yaml)
        .await
        .expect("add delay parameter");
    let templates =
        discover_tool_templates(None, &[template_path], &[]).expect("discover command template");
    let toolset = BashToolset::new(sandbox_config_for(directory.path()), templates)
        .await
        .expect("build toolset");

    let timed_out = toolset
        .invoke(
            "slow",
            json!({ "delay": 30, "timeout_secs": 1 }),
            CancellationToken::new(),
        )
        .await
        .expect("timeouts are returned as tool results");
    assert_eq!(timed_out["isError"], json!(true));
    assert!(timed_out.to_string().contains("timed out after 1s"));

    let zero = toolset
        .invoke(
            "slow",
            json!({ "delay": 0, "timeout_secs": 0 }),
            CancellationToken::new(),
        )
        .await
        .expect_err("zero timeout is no longer an unlimited deadline");
    assert!(zero.to_string().contains("between 1 and 86400"), "{zero}");

    let default_deadline = toolset
        .invoke("slow", json!({ "delay": 0 }), CancellationToken::new())
        .await
        .expect("an omitted timeout uses the default deadline");
    assert_ne!(default_deadline["isError"], json!(true));
    assert!(default_deadline.to_string().contains("finished"));
    let _ = toolset.cleanup_log_dir().await;
}

#[tokio::test]
async fn reserved_builtin_name_is_hard_error_when_explicit_and_skipped_when_auto() {
    let package = tempfile::tempdir().expect("package directory");
    let auto_dir = package.path().join("bash_tools");
    std::fs::create_dir(&auto_dir).expect("create bash_tools");
    let template_path = auto_dir.join("exec.yaml");
    write_template(&template_path, "exec", "", "echo shadowed");

    let explicit_error = discover_tool_templates(None, std::slice::from_ref(&template_path), &[])
        .expect_err("explicit built-in collision must fail");
    assert!(
        explicit_error
            .to_string()
            .contains("reserved built-in tool name `exec`"),
        "unexpected error: {explicit_error:#}"
    );

    let templates = discover_tool_templates(Some(package.path()), &[], &[])
        .expect("auto collision should be skipped");
    assert!(templates.is_empty());
    let toolset = BashToolset::new(sandbox_config_for(package.path()), templates)
        .await
        .expect("build toolset after skipped collision");
    assert_eq!(
        toolset
            .tools()
            .iter()
            .filter(|tool| tool.name == "exec")
            .count(),
        1
    );
    let result = toolset
        .invoke(
            "exec",
            json!({
                "command": "printf builtin-exec",
                "working_dir": package.path().to_string_lossy()
            }),
            CancellationToken::new(),
        )
        .await
        .expect("built-in exec remains callable");
    assert!(result.to_string().contains("builtin-exec"));
    let _ = toolset.cleanup_log_dir().await;
}

/// The MCP listing must advertise each tool's request-timeout policy in
/// `_meta` (`timeout_secs`), matching the native `BashToolset` specs. This is
/// what `harnx-mcp-bridge` copies into `ToolSpec.timeout_secs`, so a bridged
/// bash server runs under the same deadline policy as the native NATS
/// toolset: spawn/wait/exec without an elapsed deadline (a nested
/// `wait: {}` waits 120 seconds by default, longer than the caller's 60s
/// backstop), short-lived tools on the caller's backstop.
#[tokio::test]
async fn mcp_meta_timeout_policy_matches_native_toolset_specs() {
    let directory = tempfile::tempdir().expect("template directory");
    let template_path = directory.path().join("slow.yaml");
    write_template(
        &template_path,
        "slow",
        "parameters:\n  delay: { type: integer, required: true }\n",
        "sleep \"$DELAY\"",
    );
    let templates =
        discover_tool_templates(None, &[template_path], &[]).expect("discover command template");
    let server = BashServer::new_with_templates(sandbox_config(), templates.clone())
        .expect("build MCP server");

    let (client_transport, server_transport) = duplex(65_536);
    let (server_service, client_service) = tokio::join!(
        serve_server(server, server_transport),
        serve_client(TemplateClientHandler, client_transport)
    );
    let _server_service = server_service.expect("serve bash MCP server");
    let client_service = client_service.expect("serve MCP client");
    let peer = client_service.peer().clone();
    let _client_task = tokio::spawn(async move {
        let _ = client_service.waiting().await;
    });
    let advertised = peer
        .list_tools(Default::default())
        .await
        .expect("list tools")
        .tools;

    let toolset = BashToolset::new(sandbox_config(), templates)
        .await
        .expect("build toolset");

    for spec in toolset.tools() {
        let advertised_meta = advertised
            .iter()
            .find(|tool| tool.name == spec.name)
            .unwrap_or_else(|| panic!("tool '{}' not advertised over MCP", spec.name))
            .meta
            .as_ref()
            .expect("advertised tool carries _meta");
        let advertised_timeout = harnx_toolset::advertised_timeout_secs(&advertised_meta.0);
        assert_eq!(
            advertised_timeout, spec.timeout_secs,
            "MCP-advertised timeout policy for '{}' must match the native toolset",
            spec.name
        );
    }

    // Command-template tools run without an elapsed deadline in the native
    // toolset; the MCP listing must advertise the same policy.
    let slow_meta = advertised
        .iter()
        .find(|tool| tool.name == "slow")
        .expect("template tool advertised")
        .meta
        .as_ref()
        .expect("template tool carries _meta");
    assert_eq!(
        harnx_toolset::advertised_timeout_secs(&slow_meta.0),
        Some(0)
    );

    let _ = toolset.cleanup_log_dir().await;
}
