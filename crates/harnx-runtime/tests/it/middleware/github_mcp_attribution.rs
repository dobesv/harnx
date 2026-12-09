//! The example GitHub MCP server's `github-mcp-attribution` middleware, loaded
//! from the real `example_config/tool_servers/github-token.yaml` and script
//! through `Config::load_tool_servers_from_dir`, with a recording tool provider.
//!
//! The footer format is shared with the package middleware, so the contract
//! table in `github_attribution` runs against this script too.
use super::github_attribution::{
    assert_contract_cases, assert_footed, dispatch, package_config, write_args, FULL,
};
use harnx_runtime::config::{agent::Agent, AgentConfig, Config, ToolServerConfig};
use harnx_runtime::config_check::configured_names;
use harnx_runtime::server_identity::ServerIdentity;
use harnx_toolset::Registration;
use serde_json::{json, Value};
use std::path::Path;

/// The upstream GitHub MCP tools that carry a comment, reply or review body,
/// as the remote server names them. The runtime names come from
/// [`runtime_name`].
const UPSTREAM_TOOLS: [&str; 5] = [
    "add_issue_comment",
    "update_issue_comment",
    "add_reply_to_pull_request_comment",
    "add_comment_to_pending_review",
    "pull_request_review_write",
];

/// The loaded example server, still disabled as shipped.
fn example_server() -> ToolServerConfig {
    Config::load_tool_servers_from_dir(&example_dir())
        .unwrap()
        .into_iter()
        .find(|server| server.name == "github-token")
        .expect("github-token.yaml didn't load")
}

/// The name agents see for upstream tool `raw`, built the way the worker
/// builds it: the registration's server is what `harnx-mcp-remote` registers
/// under (its `--name`), the config is the tool-server file's name, and
/// `ServerIdentity::agent_visible_name` makes the model-facing name. Checked
/// from the top level and from inside a package, since the example is a
/// top-level server either way.
fn runtime_name(raw: &str) -> String {
    let server = example_server();
    let [registered] = configured_names(&server)
        .try_into()
        .unwrap_or_else(|names| panic!("github-token.yaml should register one toolset: {names:?}"));
    let registration = Registration {
        instructions_template: None,
        package: server.package.clone(),
        config: server.name.clone(),
        server: registered,
        tools: Vec::new(),
        schema_version: 0,
        proto_version: 0,
        user_id: None,
        ownerless_only: false,
        connection_id: None,
    };
    let name = ServerIdentity::agent_visible_name(None, &registration, raw);
    assert_eq!(
        ServerIdentity::agent_visible_name(Some("pantheon"), &registration, raw),
        name
    );
    name
}

fn runtime_tools() -> Vec<String> {
    UPSTREAM_TOOLS.iter().map(|raw| runtime_name(raw)).collect()
}

const FOOTED: &str = "Fixed in 1a2b3c4.\n\n---\n\n<sub>Posted by a coding agent · harnx · atlas · test:claude-opus-4-5</sub>\n\n<!-- coding-agent:v1 {\"harness\":\"harnx\",\"agent\":\"atlas\",\"model\":\"test:claude-opus-4-5\",\"session_id\":\"axmH1A\"} -->";

fn example_dir() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example_config/tool_servers")
}

/// The example `github-token` server, enabled the way a deployment would.
fn example_config() -> Config {
    let mut server = example_server();
    assert!(!server.enabled, "the example must ship disabled");
    server.enabled = true;
    Config {
        tool_servers: vec![server],
        ..Default::default()
    }
}

/// Package `bash.yaml` plus the enabled example GitHub server.
fn combined_config() -> Config {
    let mut config = package_config("pantheon");
    config.tool_servers.extend(example_config().tool_servers);
    config
}

fn args(tool: &str, body: Option<Value>) -> Value {
    let mut args = match tool.strip_prefix("github_").unwrap_or(tool) {
        "add_reply_to_pull_request_comment" => {
            json!({"owner":"dobesv","repo":"harnx","pullNumber":3336,"commentId":123456789})
        }
        "pull_request_review_write" => {
            json!({"method":"create","owner":"dobesv","repo":"harnx","pullNumber":3336,"event":"COMMENT"})
        }
        _ => json!({"owner":"dobesv","repo":"harnx","issue_number":3336}),
    };
    if let Some(body) = body {
        args["body"] = body;
    }
    args
}

fn chain_names(config: &Config) -> Vec<String> {
    config
        .resolved_middleware()
        .unwrap()
        .entries
        .iter()
        .map(|entry| entry.name.clone())
        .collect()
}

#[test]
fn github_mcp_attribution_ships_disabled_with_its_entry() {
    let server = example_server();
    assert!(!server.enabled);
    // Disabled servers contribute no middleware.
    let config = Config {
        tool_servers: vec![server],
        ..Default::default()
    };
    assert!(chain_names(&config).is_empty());
    assert_eq!(chain_names(&example_config()), ["github-mcp-attribution"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn github_mcp_attribution_foots_each_matched_tool_once() {
    for tool in runtime_tools() {
        let tool = tool.as_str();
        let input = args(tool, Some(json!("Fixed in 1a2b3c4.\n")));
        let (calls, output) = Box::pin(dispatch(example_config(), FULL, tool, input.clone())).await;
        // The middleware needs no helper tools.
        assert_eq!(calls.len(), 1, "{tool}: {calls:?}");
        assert_eq!(calls[0].0, tool);
        let mut expected = input.clone();
        expected["body"] = json!(FOOTED);
        assert_eq!(calls[0].1, expected, "{tool}");
        assert_footed(
            tool,
            "Fixed in 1a2b3c4.\n",
            calls[0].1["body"].as_str().unwrap(),
            &json!({"harness":"harnx","agent":"atlas","model":"test:claude-opus-4-5","session_id":"axmH1A"}),
        );
        // The downstream result comes back unchanged.
        assert_eq!(output, expected, "{tool}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn github_mcp_attribution_leaves_calls_without_a_body_alone() {
    for tool in runtime_tools() {
        let tool = tool.as_str();
        for body in [
            None,
            Some(json!("")),
            Some(json!(" \n\t")),
            Some(json!(null)),
            Some(json!(42)),
        ] {
            let input = args(tool, body.clone());
            let (calls, _) = Box::pin(dispatch(example_config(), FULL, tool, input.clone())).await;
            assert_eq!(calls, [(tool.to_string(), input)], "{tool} {body:?}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn github_mcp_attribution_leaves_other_github_tools_alone() {
    let near_misses = [
        runtime_name("get_issue"),
        runtime_name("create_pull_request"),
        runtime_name("add_issue_comment_x"),
        format!("x{}", runtime_name("add_issue_comment")),
        "bash_gh_pr_comment".to_string(),
    ];
    for tool in &near_misses {
        let tool = tool.as_str();
        let input = args(tool, Some(json!("Hello")));
        let (calls, _) = Box::pin(dispatch(example_config(), FULL, tool, input.clone())).await;
        assert_eq!(calls, [(tool.to_string(), input)], "{tool}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn github_mcp_attribution_contract_cases() {
    for tool in runtime_tools() {
        let tool = tool.as_str();
        Box::pin(assert_contract_cases(
            example_config,
            tool,
            args(tool, None),
        ))
        .await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn github_attribution_middleware_coexist() {
    assert_eq!(
        chain_names(&combined_config()),
        ["proxy-auth", "github-attribution", "github-mcp-attribution"]
    );
    // One footer per call, whichever middleware applies.
    let comment = runtime_name("add_issue_comment");
    for (tool, input) in [
        ("bash_gh_pr_comment", write_args("bash_gh_pr_comment")),
        (comment.as_str(), args(&comment, None)),
    ] {
        let mut input = input;
        input["body"] = json!("Fixed in 1a2b3c4.\n");
        let (calls, _) = Box::pin(dispatch(combined_config(), FULL, tool, input.clone())).await;
        assert_eq!(calls.len(), 1, "{tool}: {calls:?}");
        input["body"] = json!(FOOTED);
        assert_eq!(calls[0].1, input, "{tool}");
        assert_eq!(
            calls[0].1["body"]
                .as_str()
                .unwrap()
                .matches("<!-- coding-agent:v1 ")
                .count(),
            1
        );
    }
}

#[test]
fn github_attribution_agent_front_matter_removes_only_the_named_entry() {
    for (disabled, remaining) in [
        (
            "github-attribution",
            ["proxy-auth", "github-mcp-attribution"],
        ),
        (
            "github-mcp-attribution",
            ["proxy-auth", "github-attribution"],
        ),
    ] {
        let mut config = combined_config();
        let mut agent = AgentConfig::from_prompt("GitHub attribution opt-out");
        agent.set_name("atlas");
        agent.middleware =
            serde_json::from_value(json!([{"name":disabled,"enabled":false}])).unwrap();
        config.agent = Some(Agent::new(agent));
        assert_eq!(chain_names(&config), remaining, "{disabled}");
    }
}

/// The docs distinguish normal agent loading/activation, which fails when
/// there's no entry to remove, from CLI/TUI `use_local_agent`: the agent loads
/// there, but its tool calls fail instead.
#[test]
fn github_mcp_attribution_front_matter_disable_needs_the_server_enabled() {
    let mut config = combined_config();
    let server = config
        .tool_servers
        .iter_mut()
        .find(|server| server.name == "github-token")
        .unwrap();
    server.enabled = false;
    let mut agent = AgentConfig::from_prompt("GitHub attribution opt-out");
    agent.set_name("pantheon/atlas");
    agent.middleware =
        serde_json::from_value(json!([{"name":"github-mcp-attribution","enabled":false}])).unwrap();
    config.agent = Some(Agent::new(agent));
    let error = config.resolved_middleware().unwrap_err();
    assert!(
        format!("{error:#}").contains("cannot disable an unknown earlier entry"),
        "{error:#}"
    );
}

/// The entry's `match` covers the names the runtime actually registers for
/// this server. They're prefixed with the server's `--name` (`github`), not
/// with the tool-server file name (`github-token`).
#[test]
fn github_mcp_attribution_matches_the_registered_tool_names() {
    let chain = example_config().resolved_middleware().unwrap();
    let [entry] = chain.entries.as_slice() else {
        panic!("expected only github-mcp-attribution: {:?}", chain.entries);
    };
    for (raw, name) in UPSTREAM_TOOLS.iter().zip(runtime_tools()) {
        assert_eq!(name, format!("github_{raw}"));
        assert!(entry.matcher.is_match(&name).unwrap(), "{name} not matched");
        let from_file_name = format!("github_token_{raw}");
        assert_ne!(name, from_file_name);
    }
}
