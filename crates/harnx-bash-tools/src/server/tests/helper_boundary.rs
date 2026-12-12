// SPDX-License-Identifier: MIT OR Apache-2.0

use super::credential_env::invoke;
use super::{enabled_sandbox_config, server_with_sandbox, TestDir};
use crate::BashToolset;
use serde_json::{json, Value};
use std::{os::unix::fs::PermissionsExt, path::Path};

fn write_inspector(path: &Path) {
    std::fs::write(path, "#!/usr/bin/python3\nimport json, os, sys\nprint(json.dumps({'startup':dict(os.environ), 'cwd':os.getcwd(), 'argv':sys.argv[1:], 'child':dict(json.load(sys.stdin))}))\n").unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn report(result: &Value) -> Value {
    let parsed = super::credential_env::stdout(result).expect("JSON stdout from helper inspector");
    assert_eq!(parsed["cwd"], "/");
    assert_eq!(parsed["startup"]["PATH"], "/usr/bin:/bin");
    parsed
}

#[tokio::test]
async fn exec_and_spawn_keep_child_controls_out_of_helper_startup() {
    let directory = TestDir::new();
    let launcher = directory.path().join("trusted-helper");
    write_inspector(&launcher);
    let fake = directory.path().join("harnx-sandbox-exec");
    std::fs::write(&fake, "#!/bin/sh\nexit 98\n").unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut config = enabled_sandbox_config();
    config.sandbox_run_path = launcher.clone();
    config.env_overrides = vec![("BASE_VALUE".into(), "from-server".into())];
    let toolset =
        BashToolset::from_server(server_with_sandbox(vec![directory.path().into()], config));
    let literal = "equals=\nquote\" unicode λ ".repeat(4096);
    for tool in ["exec", "spawn"] {
        let env = json!({
            "PATH":directory.path(), "HOME":"/child/home", "TMPDIR":"/child/tmp",
            "LD_PRELOAD":"/child/preload.so", "LD_LIBRARY_PATH":"/child/lib",
            "LD_AUDIT":"/child/audit.so", "GLIBC_TUNABLES":"glibc.malloc.check=3",
            "DYLD_INSERT_LIBRARIES":"/child/dyld.so", "PYTHONPATH":"/child/python",
            "PYTHONHOME":"/child/python-home", "NODE_OPTIONS":"--require=/child/node.js",
            "BASE_VALUE":"per-call", "PROXY_TOKEN":"fixture-proxy-secret", "LITERAL":literal,
            "EMPTY":""
        });
        let mut args =
            json!({"command":"true", "working_dir":directory.path(), "diff":"none", "env":env});
        if tool == "spawn" {
            args["wait"] = json!({"seconds":10, "max_output_bytes":256000});
        } else {
            args["max_output_bytes"] = json!(256000);
        }
        let result = invoke(&toolset, tool, args).await;
        let report = report(&result);
        for (name, expected) in env.as_object().unwrap() {
            assert_eq!(report["child"][name], *expected, "{name}");
            if name != "PATH" {
                assert_eq!(report["startup"][name], Value::Null, "{name}");
            }
        }
        assert!(!report["argv"].to_string().contains("fixture-proxy-secret"));
        assert!(!report["argv"].to_string().contains("/child/preload.so"));
    }
    toolset.cleanup_log_dir().await.unwrap();
}

#[tokio::test]
async fn private_transport_preserves_template_precedence_over_server_and_sandbox_env() {
    harnx_core::require_nextest();
    let _host = crate::test_support::EnvVar::set("HARNX_BOUNDARY_VALUE", "sandbox-host");
    let directory = TestDir::new();
    let launcher = directory.path().join("trusted-helper");
    write_inspector(&launcher);
    let template = serde_yaml::from_str("name: scoped\nenv_passthrough: [HARNX_BOUNDARY_VALUE]\nenv: {HARNX_BOUNDARY_VALUE: fixed}\nparameters:\n  input: {type: string, required: true}\nsandbox: {env: [HARNX_BOUNDARY_VALUE]}\nscript: 'true'\n").unwrap();
    let mut config = enabled_sandbox_config();
    config.sandbox_run_path = launcher;
    config.env_overrides = vec![
        ("HARNX_BOUNDARY_VALUE".into(), "server".into()),
        ("INPUT".into(), "server".into()),
    ];
    let server = super::server_with_sandbox(vec![directory.path().into()], config);
    let server = crate::server::BashServer::new_with_templates(
        server.inner.sandbox_config.clone(),
        vec![template],
    )
    .unwrap();
    let toolset = BashToolset::from_server(server);
    let result = invoke(&toolset, "scoped", json!({"input":"parameter"})).await;
    let report = report(&result);
    assert_eq!(report["child"]["HARNX_BOUNDARY_VALUE"], "fixed");
    assert_eq!(report["child"]["INPUT"], "parameter");
    assert_eq!(report["startup"]["HARNX_BOUNDARY_VALUE"], Value::Null);
    assert_eq!(report["startup"]["INPUT"], Value::Null);
    toolset.cleanup_log_dir().await.unwrap();
}
