//! Shipped package → in-process middleware → real NATS proxy/bash services.
#![cfg(unix)]

use crate::common::{spawn_nats_server_with_options, SpawnNatsServerOptions};
use anyhow::{Context, Result};
use harnx_core::{
    abort::create_abort_signal,
    instance::{ServerScope, HARNX_SERVER_SCOPE},
    tool::{ToolCall, ToolProvider},
};
use harnx_engine::tool::{eval_tool_calls, ToolEvalContext};
use harnx_runtime::{
    config::{Config, ConfigLock, GlobalConfig, ToolServerConfig},
    nats_tool_provider::NatsToolProvider,
    nats_worker::{ToolServerStartConfig, ToolServerSupervisor},
    tool::{build_tool_eval_context_with_provider, BuildToolEvalContextParams},
};
use serde_json::{json, Value};
use std::{path::Path, sync::Arc, time::Duration};
use tokio::process::{Child, Command};

pub(super) const TOKEN: &str = "proxy-middleware-test";
const STARTUP: Duration = Duration::from_secs(20);
const CLIENT: &str = include_str!("proxy_auth_client.py");
const HOST_CONFIG: &str = "version: 1\ncurrent_profile: cloud:account\nprofiles:\n    - site: example.atlassian.net\n      cloud_id: cloud\n      account_id: account\n      email: test@example.invalid\n      auth_type: api_token\n";
// Terminal stage echoes transformed headers without making upstream requests.
const ECHO: &str =
    "if .method != \"CONNECT\" then .respond = {status: 200, body: (.headers | tojson)} end";

// qual:allow(unsafe) reason: "Nextest isolates this process; config loading and NATS discovery read environment variables."
pub(super) fn configure_environment(root: &Path, url: &str, scope: &ServerScope) {
    harnx_core::require_nextest();
    // SAFETY: nextest isolates each test in its own process. No concurrent tests
    // read this environment, and child services get explicit fixture settings.
    unsafe {
        std::env::set_var("HARNX_CONFIG_DIR", root);
        std::env::set_var("HARNX_NATS_URL", url);
        std::env::set_var("HARNX_NATS_TOKEN", TOKEN);
        std::env::set_var(HARNX_SERVER_SCOPE, scope.as_str());
    }
}

fn shipped_config(root: &Path, package: &str) -> Result<Config> {
    let packages = root.join("packages");
    std::fs::create_dir_all(&packages)?;
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packages")
        .join(package);
    std::os::unix::fs::symlink(source, packages.join(package))?;
    let path = root.join("config.yaml");
    std::fs::write(&path, "use_tools: [bash_exec, bash_spawn, bash_wait]\n")?;
    let mut config = Config::load_from_file(&path)?;
    config.tool_servers.retain(|s| {
        s.package.as_deref() == Some(package) && matches!(s.name.as_str(), "bash" | "proxy_auth")
    });
    assert_eq!(config.tool_servers.len(), 2);
    let host_config = root.join("jira_config.yaml");
    std::fs::write(&host_config, HOST_CONFIG)?;
    for server in &mut config.tool_servers {
        assert!(
            server.hooks.is_none(),
            "shipped proxy auth must not use hooks"
        );
        server.command = binary(&server.command).to_string_lossy().into_owned();
        if server.name == "bash" {
            // This fixture tests middleware/transport, not nested OS sandboxing.
            // The outer nextest runner already owns isolation; some CI hosts
            // cannot create the second sandbox required by the bash service.
            server.args.push("--no-sandbox".into());
        }
        if server.name == "proxy_auth" {
            server.args.extend(["--hook".into(), ECHO.into()]);
            server.env.extend([
                ("GITHUB_TOKEN".into(), "fixture-github-token".into()),
                (
                    "HARNX_JIRA_TOKEN_CMD".into(),
                    "printf fixture-jira-token".into(),
                ),
                (
                    "ACLI_HOST_CONFIG".into(),
                    host_config.to_string_lossy().into_owned(),
                ),
            ]);
        }
    }
    let names: Vec<_> = config
        .resolved_middleware()?
        .entries
        .into_iter()
        .map(|entry| entry.name)
        .collect();
    assert_eq!(names, ["proxy-auth", "github-attribution"]);
    Ok(config)
}

pub(super) fn binary(name: &str) -> std::path::PathBuf {
    let path = harnx_core::bin_dir_of_exe(&std::env::current_exe().unwrap()).join(name);
    assert!(
        path.is_file(),
        "build {name} before running proxy middleware tests: {}",
        path.display()
    );
    path
}

pub(super) fn deploy_independently(
    server: &ToolServerConfig,
    root: &Path,
    scope: &ServerScope,
    url: &str,
) -> Result<Child> {
    let mut command = Command::new(&server.command);
    command
        .args(&server.args)
        .args(["--name", &server.name])
        .envs(&server.env)
        .env("HARNX_NATS_URL", url)
        .env("HARNX_NATS_TOKEN", TOKEN)
        .env(HARNX_SERVER_SCOPE, scope.as_str())
        .env("HARNX_SERVER_CONFIG", &server.name)
        .env("HARNX_SERVER_PACKAGE", server.package.as_deref().unwrap())
        .env(
            "HARNX_PACKAGE_DIR",
            root.join("packages")
                .join(server.package.as_deref().unwrap()),
        )
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::inherit())
        .kill_on_drop(true);
    command.spawn().context("deploy independent tool server")
}

async fn discover(config: &Config, scope: &ServerScope, package: &str) -> Arc<NatsToolProvider> {
    tokio::time::timeout(STARTUP, async {
        loop {
            if let Ok(provider) =
                NatsToolProvider::discover(config, scope.clone(), Default::default(), Some(package))
                    .await
            {
                if provider.has_tool("bash_exec")
                    && provider.has_tool("bash_spawn")
                    && provider.has_tool("proxy_auth_environment")
                {
                    return Arc::new(provider);
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("both proxy/bash tool servers register")
}

pub(super) async fn invoke(ctx: &ToolEvalContext, name: &str, args: Value) -> Value {
    let result = Box::pin(eval_tool_calls(
        ctx,
        vec![ToolCall::new(
            name.into(),
            args,
            Some(uuid::Uuid::new_v4().to_string()),
            None,
        )],
        &create_abort_signal(),
    ))
    .await
    .unwrap()
    .remove(0);
    assert_ne!(result.output["is_error"], true, "{}", result.output);
    assert_ne!(result.output["isError"], true, "{}", result.output);
    // Bash tools return the same human-readable envelope over NATS and MCP.
    let text = result.output["content"][0]["text"].as_str().unwrap();
    let yaml = text
        .strip_prefix("```yaml\n")
        .unwrap()
        .split("\n```")
        .next()
        .unwrap();
    let mut output: Value = serde_yaml::from_str(yaml).unwrap();
    let stdout = text
        .split("<!-- start stdout -->\n```\n")
        .nth(1)
        .unwrap()
        .split("\n```\n<!-- end stdout -->")
        .next()
        .unwrap();
    output["stdout"] = json!(stdout);
    output["diagnostic"] = json!(text);
    output
}

async fn check_exec_and_spawn(ctx: &ToolEvalContext) {
    for name in ["bash_exec", "bash_spawn"] {
        let mut args = json!({"command": CLIENT, "env": {"CALLER_VALUE":"kept"}});
        if name == "bash_spawn" {
            args["wait"] = json!({"seconds":30});
        }
        let mut result = invoke(ctx, name, args).await;
        if name == "bash_spawn" && result["status"] == "running" {
            result = invoke(
                ctx,
                "bash_wait",
                json!({"execution_id":result["execution_id"],"seconds":30}),
            )
            .await;
        }
        assert_eq!(result["exit_code"], 0, "{name}: {result}");
        assert!(
            result["stdout"]
                .as_str()
                .unwrap()
                .contains("PROXY_MIDDLEWARE_OK"),
            "{name}: {result}"
        );
        let result = invoke(
            ctx,
            name,
            json!({
                "command":"printf '%s' \"$HTTPS_PROXY|$SSL_CERT_FILE|$CALLER_VALUE\"",
                // The first call above sends the legacy map; this one sends the list form.
                "env":[
                    {"name":"HTTPS_PROXY","value":"caller-proxy"},
                    {"name":"SSL_CERT_FILE","value":"caller-ca"},
                    {"name":"CALLER_VALUE","value":"kept"}
                ],
                "wait": if name == "bash_spawn" { json!({"seconds":30}) } else { Value::Null }
            }),
        )
        .await;
        assert_eq!(result["exit_code"], 0, "{name}: {result}");
        assert!(
            result["stdout"]
                .as_str()
                .unwrap()
                .contains("caller-proxy|caller-ca|kept"),
            "{name}: {result}"
        );
    }
}

async fn run(package: &str, managed: bool) -> Result<()> {
    harnx_core::require_nextest();
    let Some(nats) = spawn_nats_server_with_options(SpawnNatsServerOptions {
        auth_token: Some(TOKEN.into()),
    })
    .await?
    else {
        return Ok(());
    };
    let root = tempfile::tempdir()?;
    let scope = ServerScope::new();
    configure_environment(root.path(), nats.url(), &scope);
    let config = shipped_config(root.path(), package)?;
    let mut independent = Vec::new();
    let supervisor = if managed {
        let client = async_nats::ConnectOptions::new()
            .token(TOKEN.into())
            .connect(nats.url())
            .await?;
        let supervisor = ToolServerSupervisor::start_local(
            ToolServerStartConfig::new(client, scope.clone(), nats.url(), TOKEN)
                .inheriting_child_output(),
            &config.tool_servers,
        )
        .await?;
        assert!(supervisor.unregistered_servers().is_empty());
        Some(supervisor)
    } else {
        for server in &config.tool_servers {
            independent.push(deploy_independently(
                server,
                root.path(),
                &scope,
                nats.url(),
            )?);
        }
        None
    };
    let provider = discover(&config, &scope, package).await;
    *config.nats_tool_declarations.write() = provider.declarations().to_vec();
    let config: GlobalConfig = Arc::new(ConfigLock::new(config));
    let mut params = BuildToolEvalContextParams::new(&config, &scope);
    params.current_agent_package = Some(package.into());
    let ctx = Box::pin(build_tool_eval_context_with_provider(params, provider)).await;
    Box::pin(check_exec_and_spawn(&ctx)).await;
    if let Some(supervisor) = supervisor {
        supervisor.shutdown().await;
    }
    for mut child in independent {
        child.kill().await?;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn middleware_proxy_pantheon_managed() -> Result<()> {
    Box::pin(run("pantheon", true)).await
}
#[tokio::test(flavor = "multi_thread")]
async fn middleware_proxy_pantheon_unmanaged() -> Result<()> {
    Box::pin(run("pantheon", false)).await
}
#[tokio::test(flavor = "multi_thread")]
async fn middleware_proxy_coding_managed() -> Result<()> {
    Box::pin(run("coding", true)).await
}
#[tokio::test(flavor = "multi_thread")]
async fn middleware_proxy_coding_unmanaged() -> Result<()> {
    Box::pin(run("coding", false)).await
}
