//! Platform-independent coverage of the example AWS and Kubernetes credential
//! middleware: caller env shapes, validation and provider precedence.
use super::fixture::Fixture;
use harnx_core::{
    abort::{create_abort_signal, AbortSignal},
    middleware::MiddlewareOrigin,
    tool::{ToolCall, ToolError, ToolProvider, ToolProviderOutput},
};
use harnx_engine::tool::eval_tool_calls;
use harnx_runtime::config::{Config, ConfigLock, ToolServerConfig};
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::{path::Path, sync::Arc};

/// (tool server YAML basename, environment tool) for each example provider.
const PROVIDERS: [(&str, &str); 2] = [
    ("aws_creds", "aws_creds_environment"),
    ("k8s_creds", "k8s_creds_environment"),
];

struct EnvironmentProvider {
    environment_tool: &'static str,
    calls: Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl ToolProvider for EnvironmentProvider {
    fn name(&self) -> &str {
        "credential-policy-fixture"
    }
    fn has_tool(&self, name: &str) -> bool {
        name == self.environment_tool || matches!(name, "bash_exec" | "bash_spawn")
    }
    async fn call_tool(
        &self,
        name: &str,
        args: Value,
        _abort: &AbortSignal,
    ) -> Result<ToolProviderOutput, ToolError> {
        self.calls.lock().push(name.into());
        Ok(ToolProviderOutput::new(if name == self.environment_tool {
            json!({"env": {"PROVIDED": "provider", "SHARED": "provider"}, "filesystem": {}})
        } else {
            args
        }))
    }
}

/// Runs `tool` through one example provider's middleware with caller `env`
/// (omitted when `None`) and returns the result plus the tools it reached.
async fn run(
    server_name: &str,
    environment_tool: &'static str,
    tool: &str,
    env: Option<Value>,
) -> (Value, Vec<String>) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example_config/credential-tools");
    let path = root.join(format!("tool_servers/{server_name}.yaml"));
    let mut server: ToolServerConfig =
        serde_yaml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    server.name = server_name.into();
    server.middleware.origin = Some(MiddlewareOrigin {
        file: path,
        base_dir: root,
    });
    let config = Config {
        data: harnx_core::config_data::ConfigData {
            use_tools: Some(vec!["bash_exec".into(), "bash_spawn".into()]),
            ..Default::default()
        },
        tool_servers: vec![server],
        ..Default::default()
    };
    *config.nats_tool_declarations.write() = [environment_tool, "bash_exec", "bash_spawn"]
        .into_iter()
        .map(|name| {
            serde_json::from_value(
                json!({"name":name,"description":"fixture","parameters":{"type":"object"}}),
            )
            .unwrap()
        })
        .collect();
    let mut fixture = Fixture::with_config(Arc::new(ConfigLock::new(config))).await;
    let provider = Arc::new(EnvironmentProvider {
        environment_tool,
        calls: Mutex::new(vec![]),
    });
    fixture.ctx.providers.push(provider.clone());
    let mut args = json!({"command": "unchanged"});
    if let Some(env) = env {
        args["env"] = env;
    }
    let result = Box::pin(eval_tool_calls(
        &fixture.ctx,
        vec![ToolCall::new(tool.into(), args, Some("outer".into()), None)],
        &create_abort_signal(),
    ))
    .await
    .unwrap()
    .remove(0);
    let calls = provider.calls.lock().clone();
    (result.output, calls)
}

fn provider_entries() -> Vec<Value> {
    vec![
        json!({"name": "PROVIDED", "value": "provider"}),
        json!({"name": "SHARED", "value": "provider"}),
    ]
}

#[tokio::test]
async fn credential_middleware_accepts_list_map_and_missing_env_with_provider_winning() {
    let caller = json!([
        {"name": "KEEP", "value": "caller"},
        {"name": "SHARED", "value": "caller"},
    ]);
    let legacy_map = json!({"KEEP": "caller", "SHARED": "caller"});
    for (server, environment_tool) in PROVIDERS {
        for tool in ["bash_exec", "bash_spawn"] {
            for (env, kept) in [
                (None, vec![]),
                (Some(Value::Null), vec![]),
                (Some(json!([])), vec![]),
                (
                    Some(caller.clone()),
                    vec![json!({"name": "KEEP", "value": "caller"})],
                ),
                (
                    Some(legacy_map.clone()),
                    vec![json!({"name": "KEEP", "value": "caller"})],
                ),
            ] {
                let label = format!("{server} {tool} {env:?}");
                let (output, calls) = Box::pin(run(server, environment_tool, tool, env)).await;
                assert_eq!(output["command"], "unchanged", "{label}: {output}");
                let mut expected = kept;
                expected.extend(provider_entries());
                assert_eq!(output["env"], Value::Array(expected), "{label}");
                assert_eq!(calls, [environment_tool, tool], "{label}");
            }
        }
    }
}

#[tokio::test]
async fn credential_middleware_rejects_bad_caller_env_before_dispatch() {
    let bad = [
        (json!("KEEP=caller"), "caller env must be a list"),
        (json!(7), "caller env must be a list"),
        (json!(["SHARED"]), "caller env entry 0 must be an object"),
        (
            json!([["SHARED", "x"]]),
            "caller env entry 0 must be an object",
        ),
        (
            json!([{"name": "KEEP", "value": "a"}, {"name": "SHARED"}]),
            "caller env entry 1 must be an object",
        ),
        (
            json!([{"name": "SHARED", "value": 1}]),
            "caller env entry 0 must be an object",
        ),
        (
            json!([{"name": ["SHARED"], "value": "x"}]),
            "caller env entry 0 must be an object",
        ),
        (
            json!([{"name": "SHARED", "value": "x", "extra": true}]),
            "caller env entry 0 must be an object",
        ),
        (json!({"SHARED": 1}), "caller env entry 0 must be an object"),
        // A repeated provider-owned name would otherwise be filtered out unseen.
        (
            json!([{"name": "SHARED", "value": "secret-a"}, {"name": "SHARED", "value": "secret-b"}]),
            "caller env sets SHARED more than once",
        ),
    ];
    for (server, environment_tool) in PROVIDERS {
        for (env, message) in &bad {
            let label = format!("{server} {env}");
            let (output, calls) = Box::pin(run(
                server,
                environment_tool,
                "bash_exec",
                Some(env.clone()),
            ))
            .await;
            assert_eq!(output["is_error"], true, "{label}: {output}");
            let text = output.to_string();
            assert!(text.contains(message), "{label}: {text}");
            for leaked in ["AttributeError", "TypeError", "KeyError", "secret-"] {
                assert!(!text.contains(leaked), "{label}: {text}");
            }
            assert_eq!(calls, [environment_tool], "{label}");
        }
    }
}
