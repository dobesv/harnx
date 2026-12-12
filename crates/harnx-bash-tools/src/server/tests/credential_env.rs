// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{disabled_sandbox_config, enabled_sandbox_config, server_with_sandbox, TestDir};
use crate::server::{BashServer, CommandBuildCtx, TemplateSandbox};
use crate::test_support::EnvVar;
use crate::{tool_template::ToolTemplate, BashToolset};
use anyhow::Context;
use harnx_tool_allow::ResolvedAllowlist;
use harnx_toolset::{ToolInvocation, ToolInvocationContext, Toolset};
use serde_json::{json, Value};
use std::{collections::HashMap, process::Stdio, sync::Arc};
use tokio_util::sync::CancellationToken;

const NAMES: [&str; 3] = ["GH_TOKEN", "GITHUB_TOKEN", "HARNX_REVIEW_TOKEN"];

pub(super) async fn invoke(toolset: &BashToolset, tool: &str, args: Value) -> Value {
    toolset
        .invoke_with_context(ToolInvocation {
            tool: tool.into(),
            args,
            context: ToolInvocationContext::default(),
            cancel: CancellationToken::new(),
        })
        .await
        .unwrap()
}

pub(super) fn stdout(result: &Value) -> anyhow::Result<Value> {
    let text = result["content"][0]["text"]
        .as_str()
        .context("tool result must contain text")?;
    assert!(text.contains("exit_code: 0"), "{result}");
    let (_, output) = text
        .split_once("<!-- start stdout -->\n```\n")
        .context("tool result must contain stdout block")?;
    let (output, _) = output
        .split_once("\n```")
        .context("stdout block must have closing fence")?;
    serde_json::from_str(output).context("stdout must contain JSON")
}

#[tokio::test]
async fn template_env_passthrough_is_scoped_without_sandbox_and_with_disabled_template() {
    // Nextest isolates host env; setup happens before child tasks spawn.
    harnx_core::require_nextest();
    let _secrets: Vec<_> = NAMES
        .iter()
        .map(|name| EnvVar::set(name, "fixture-host-secret"))
        .collect();
    let _missing = EnvVar::unset("HARNX_TEST_MISSING_SCOPED_ENV");
    let directory = TestDir::new();
    let script = "#!/usr/bin/env python3\nimport os, json\nprint(json.dumps({k: os.environ.get(k) for k in ['GH_TOKEN', 'GITHUB_TOKEN', 'HARNX_REVIEW_TOKEN', 'HARNX_TEST_MISSING_SCOPED_ENV']}))";
    for server_enabled in [false, true] {
        let yaml = format!("name: scoped\nenv_passthrough: [GH_TOKEN, HARNX_REVIEW_TOKEN, HARNX_TEST_MISSING_SCOPED_ENV]\nenv: {{ HARNX_REVIEW_TOKEN: fixed }}\nsandbox: {{ enabled: false, env: [GITHUB_TOKEN] }}\nscript: {}", serde_json::to_string(script).unwrap());
        let template: ToolTemplate = serde_yaml::from_str(&yaml).unwrap();
        let mut config = disabled_sandbox_config();
        config.enabled = server_enabled;
        let mut allowlist = ResolvedAllowlist::new();
        allowlist.insert_rwx(directory.path());
        config.allowlist = Arc::new(allowlist);
        let server = BashServer::new_with_templates(config, vec![template]).unwrap();
        let toolset = BashToolset::from_server(server);
        let result = invoke(&toolset, "scoped", json!({})).await;
        assert_eq!(
            stdout(&result).expect("successful tool result with JSON stdout"),
            json!({"GH_TOKEN":"fixture-host-secret", "GITHUB_TOKEN":null, "HARNX_REVIEW_TOKEN":"fixed", "HARNX_TEST_MISSING_SCOPED_ENV":null})
        );
        if !server_enabled {
            for tool in ["exec", "spawn"] {
                let mut args =
                    json!({"command":script, "working_dir":directory.path(), "diff":"none"});
                if tool == "spawn" {
                    args["wait"] = json!({"seconds":10});
                }
                let result = invoke(&toolset, tool, args).await;
                assert_eq!(
                    stdout(&result).expect("successful tool result with JSON stdout"),
                    json!({"GH_TOKEN":null, "GITHUB_TOKEN":null, "HARNX_REVIEW_TOKEN":null, "HARNX_TEST_MISSING_SCOPED_ENV":null})
                );
            }
        }
        toolset.cleanup_log_dir().await.unwrap();
    }
}

#[tokio::test]
async fn sandbox_launcher_environment_and_argv_do_not_leak_ambient_credentials() {
    use std::os::unix::fs::PermissionsExt;
    // Nextest isolates host env; setup happens before child tasks spawn.
    harnx_core::require_nextest();
    let _secrets: Vec<_> = NAMES
        .iter()
        .map(|name| EnvVar::set(name, "fixture-ambient-secret"))
        .collect();
    let directory = TestDir::new();
    let launcher = directory.path().join("inspect-launcher.py");
    // Inspect the actual exec boundary without claiming namespace confinement.
    std::fs::write(&launcher, "#!/usr/bin/python3\nimport json, os, sys\nprint(json.dumps({'argv':sys.argv[1:], 'startup_env':dict(os.environ), 'cwd':os.getcwd(), 'env':dict(json.load(sys.stdin))}))\n").unwrap();
    std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut config = enabled_sandbox_config();
    config.sandbox_run_path = launcher;
    let server = server_with_sandbox(vec![directory.path().to_path_buf()], config);
    for extra in [
        None,
        Some(HashMap::from([
            ("HARNX_REVIEW_TOKEN".into(), "fixture-scoped-secret".into()),
            ("PROXY_TOKEN".into(), "fixture-proxy-secret".into()),
        ])),
    ] {
        // Preserve explicit/per-call precedence over legacy sandbox.env.
        let pass_env = vec!["HARNX_REVIEW_TOKEN".to_string()];
        let template_sandbox = extra.as_ref().map(|_| TemplateSandbox {
            enabled: true,
            read_paths: &[],
            write_paths: &[],
            pass_env: &pass_env,
            no_network: false,
        });
        let mut command = server
            .build_command_with_sandbox(
                CommandBuildCtx {
                    working_dir: directory.path(),
                    exec_dir: directory.path(),
                    command: "true",
                    env: extra.as_ref(),
                },
                template_sandbox,
                Stdio::piped(),
                Stdio::piped(),
            )
            .await
            .unwrap();
        let output = Box::into_pin(command.spawn().unwrap().wait_with_output())
            .await
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(value["cwd"], "/");
        assert_eq!(value["startup_env"]["PATH"], "/usr/bin:/bin");
        for name in NAMES.into_iter().chain(["PROXY_TOKEN"]) {
            assert_eq!(value["startup_env"][name], Value::Null, "{value}");
        }
        assert_eq!(value["env"]["GH_TOKEN"], Value::Null);
        assert_eq!(value["env"]["GITHUB_TOKEN"], Value::Null);
        let args = value["argv"].to_string();
        assert!(!args.contains("secret"), "{args}");
        if extra.is_some() {
            assert_eq!(value["env"]["HARNX_REVIEW_TOKEN"], "fixture-scoped-secret");
            assert_eq!(value["env"]["PROXY_TOKEN"], "fixture-proxy-secret");
            let argv = value["argv"].as_array().unwrap();
            assert!(argv.contains(&json!("--env-stdin")));
            assert!(!argv.contains(&json!("--env")));
            assert!(!argv.contains(&json!("HARNX_REVIEW_TOKEN")));
        } else {
            assert_eq!(value["env"]["HARNX_REVIEW_TOKEN"], Value::Null);
        }
    }
    let template: ToolTemplate = serde_yaml::from_str(
        "name: scoped\nenv_passthrough: [HARNX_REVIEW_TOKEN]\nscript: 'true'\n",
    )
    .unwrap();
    let toolset = BashToolset::from_server(
        BashServer::new_with_templates(server.inner.sandbox_config.clone(), vec![template])
            .unwrap(),
    );
    let value = stdout(&invoke(&toolset, "scoped", json!({})).await)
        .expect("successful tool result with JSON stdout");
    assert_eq!(value["env"]["HARNX_REVIEW_TOKEN"], "fixture-ambient-secret");
    assert_eq!(value["env"]["GH_TOKEN"], Value::Null);
    assert_eq!(value["env"]["GITHUB_TOKEN"], Value::Null);
    assert!(!value["argv"].to_string().contains("secret"));
    toolset.cleanup_log_dir().await.unwrap();
}
