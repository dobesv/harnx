//! The shipped `github-attribution` middleware, loaded from the packages' real
//! `tool_servers/bash.yaml` and script with a recording tool provider.
//!
//! `CONTRACT_CASES` and `assert_contract_cases` pin the footer format shared by
//! every GitHub attribution middleware. The GitHub MCP middleware in
//! `example_config` runs the same table against its own script.
use super::fixture::Fixture;
use harnx_core::{
    abort::{create_abort_signal, AbortSignal},
    middleware::MiddlewareOrigin,
    model::Model,
    tool::{ToolCall, ToolError, ToolProvider, ToolProviderOutput},
};
use harnx_engine::tool::eval_tool_calls;
use harnx_runtime::config::{
    agent::Agent, session, AgentConfig, Config, ConfigLock, ToolServerConfig,
};
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::{path::Path, sync::Arc};

pub(super) const MARKER: &str = "<!-- coding-agent:v1 ";

/// Who the runtime says is calling. `agent` is the agent name as configured
/// (`%%` is the unnamed-agent sentinel), `model` the model name under the
/// `test` client (so the model ID is `test:<model>`), and `session_id` the
/// local session ID.
#[derive(Clone, Copy, Debug)]
pub(super) struct Identity {
    pub agent: &'static str,
    pub model: Option<&'static str>,
    pub session_id: Option<&'static str>,
}

pub(super) const FULL: Identity = Identity {
    agent: "atlas",
    model: Some("claude-opus-4-5"),
    session_id: Some("axmH1A"),
};

const UNKNOWN: Identity = Identity {
    agent: "%%",
    model: None,
    session_id: None,
};

pub(super) struct ContractCase {
    pub name: &'static str,
    pub identity: Identity,
    pub body: &'static str,
    /// The body the tool must receive; `None` means byte-for-byte unchanged.
    pub expected: Option<&'static str>,
    /// Decoded marker JSON, for footed results.
    pub record: Option<fn() -> Value>,
    /// `Some(n)`: prefix the body (and `expected`) with `é`s so the footed
    /// body is `GITHUB_BODY_LIMIT + n` characters long. `é` is two bytes in
    /// UTF-8, so a script counting bytes instead of characters fails the row.
    pub fill: Option<usize>,
}

/// GitHub's maximum comment body length, in characters.
const GITHUB_BODY_LIMIT: usize = 65_536;

const HELLO_UNKNOWN_FOOTED: &str = "Hello\n\n---\n\n<sub>Posted by a coding agent · harnx</sub>\n\n<!-- coding-agent:v1 {\"harness\":\"harnx\"} -->";

const FULL_FOOTED: &str = "Fixed in 1a2b3c4.\n\n---\n\n<sub>Posted by a coding agent · harnx · atlas · test:claude-opus-4-5</sub>\n\n<!-- coding-agent:v1 {\"harness\":\"harnx\",\"agent\":\"atlas\",\"model\":\"test:claude-opus-4-5\",\"session_id\":\"axmH1A\"} -->";

fn full_record() -> Value {
    json!({"harness":"harnx","agent":"atlas","model":"test:claude-opus-4-5","session_id":"axmH1A"})
}

/// The footer contract from the plan, one row per rule.
pub(super) const CONTRACT_CASES: &[ContractCase] = &[
    ContractCase {
        name: "full identity, trailing whitespace trimmed",
        identity: FULL,
        body: "Fixed in 1a2b3c4.\n\n \t\n",
        expected: Some(FULL_FOOTED),
        record: Some(full_record),
        fill: None,
    },
    ContractCase {
        name: "shell and markup in the body kept verbatim",
        identity: FULL,
        body: "--leading dash 'single' \"double\" $(rm -rf /) `id` <b>x</b> \\n\n\n",
        expected: Some("--leading dash 'single' \"double\" $(rm -rf /) `id` <b>x</b> \\n\n\n---\n\n<sub>Posted by a coding agent · harnx · atlas · test:claude-opus-4-5</sub>\n\n<!-- coding-agent:v1 {\"harness\":\"harnx\",\"agent\":\"atlas\",\"model\":\"test:claude-opus-4-5\",\"session_id\":\"axmH1A\"} -->"),
        record: Some(full_record),
        fill: None,
    },
    ContractCase {
        name: "already footed",
        identity: FULL,
        body: FULL_FOOTED,
        expected: None,
        record: None,
        fill: None,
    },
    ContractCase {
        name: "already footed with trailing whitespace",
        identity: FULL,
        body: "Fixed in 1a2b3c4.\n\n---\n\n<sub>Posted by a coding agent · harnx · atlas · test:claude-opus-4-5</sub>\n\n<!-- coding-agent:v1 {\"harness\":\"harnx\",\"agent\":\"atlas\",\"model\":\"test:claude-opus-4-5\",\"session_id\":\"axmH1A\"} -->\n\n \t\n",
        expected: None,
        record: None,
        fill: None,
    },
    ContractCase {
        name: "footed by another agent",
        identity: FULL,
        body: "Done.\n\n<!-- coding-agent:v1 {\"harness\":\"harnx\",\"agent\":\"other\"} -->",
        expected: None,
        record: None,
        fill: None,
    },
    ContractCase {
        name: "malformed terminal lookalike",
        identity: FULL,
        body: "Done.\n<!-- coding-agent:v1 {not json -->\n",
        expected: None,
        record: None,
        fill: None,
    },
    ContractCase {
        name: "lookalike that isn't last still gets a footer",
        identity: UNKNOWN,
        body: "<!-- coding-agent:v1 {} --> quoted earlier",
        expected: Some("<!-- coding-agent:v1 {} --> quoted earlier\n\n---\n\n<sub>Posted by a coding agent · harnx</sub>\n\n<!-- coding-agent:v1 {\"harness\":\"harnx\"} -->"),
        record: Some(|| json!({"harness":"harnx"})),
        fill: None,
    },
    ContractCase {
        name: "marker closed early, then another comment, still gets a footer",
        identity: UNKNOWN,
        body: "<!-- coding-agent:v1 {} -->\n<!-- user note -->",
        expected: Some("<!-- coding-agent:v1 {} -->\n<!-- user note -->\n\n---\n\n<sub>Posted by a coding agent · harnx</sub>\n\n<!-- coding-agent:v1 {\"harness\":\"harnx\"} -->"),
        record: Some(|| json!({"harness":"harnx"})),
        fill: None,
    },
    ContractCase {
        name: "empty body",
        identity: FULL,
        body: "",
        expected: None,
        record: None,
        fill: None,
    },
    ContractCase {
        name: "whitespace-only body",
        identity: FULL,
        body: " \n\t\n ",
        expected: None,
        record: None,
        fill: None,
    },
    ContractCase {
        name: "unnamed agent, no model, no session",
        identity: UNKNOWN,
        body: "Hello",
        expected: Some(HELLO_UNKNOWN_FOOTED),
        record: Some(|| json!({"harness":"harnx"})),
        fill: None,
    },
    ContractCase {
        name: "empty agent name, session without model",
        identity: Identity {
            agent: "",
            model: None,
            session_id: Some("axmH1A"),
        },
        body: "Hello",
        expected: Some("Hello\n\n---\n\n<sub>Posted by a coding agent · harnx</sub>\n\n<!-- coding-agent:v1 {\"harness\":\"harnx\",\"session_id\":\"axmH1A\"} -->"),
        record: Some(|| json!({"harness":"harnx","session_id":"axmH1A"})),
        fill: None,
    },
    ContractCase {
        name: "package-qualified agent, model without session",
        identity: Identity {
            agent: "pantheon/atlas",
            model: Some("m"),
            session_id: None,
        },
        body: "Hello",
        expected: Some("Hello\n\n---\n\n<sub>Posted by a coding agent · harnx · pantheon/atlas · test:m</sub>\n\n<!-- coding-agent:v1 {\"harness\":\"harnx\",\"agent\":\"pantheon/atlas\",\"model\":\"test:m\"} -->"),
        record: Some(|| json!({"harness":"harnx","agent":"pantheon/atlas","model":"test:m"})),
        fill: None,
    },
    ContractCase {
        name: "comment terminators and quotes in identity",
        identity: Identity {
            agent: "a-->b",
            model: Some("\"q\"<c>--->"),
            session_id: Some("s--x"),
        },
        body: "Hello",
        expected: Some("Hello\n\n---\n\n<sub>Posted by a coding agent · harnx · a--&gt;b · test:\"q\"&lt;c&gt;---&gt;</sub>\n\n<!-- coding-agent:v1 {\"harness\":\"harnx\",\"agent\":\"a-\\u002d\\u003eb\",\"model\":\"test:\\\"q\\\"\\u003cc\\u003e-\\u002d-\\u003e\",\"session_id\":\"s-\\u002dx\"} -->"),
        record: Some(|| json!({"harness":"harnx","agent":"a-->b","model":"test:\"q\"<c>--->","session_id":"s--x"})),
        fill: None,
    },
    ContractCase {
        name: "markup in identity is escaped only in the visible line",
        identity: Identity {
            agent: "R&D",
            model: Some("x</sub><b>y"),
            session_id: Some("axmH1A"),
        },
        body: "Hello",
        expected: Some("Hello\n\n---\n\n<sub>Posted by a coding agent · harnx · R&amp;D · test:x&lt;/sub&gt;&lt;b&gt;y</sub>\n\n<!-- coding-agent:v1 {\"harness\":\"harnx\",\"agent\":\"R&D\",\"model\":\"test:x\\u003c/sub\\u003e\\u003cb\\u003ey\",\"session_id\":\"axmH1A\"} -->"),
        record: Some(|| json!({"harness":"harnx","agent":"R&D","model":"test:x</sub><b>y","session_id":"axmH1A"})),
        fill: None,
    },
    ContractCase {
        name: "footed body exactly at GitHub's length limit",
        identity: UNKNOWN,
        body: "Hello",
        expected: Some(HELLO_UNKNOWN_FOOTED),
        record: Some(|| json!({"harness":"harnx"})),
        fill: Some(0),
    },
    ContractCase {
        name: "footer would exceed GitHub's length limit, passes through",
        identity: UNKNOWN,
        body: "Hello",
        expected: None,
        record: None,
        fill: Some(1),
    },
];

/// Answers every listed tool with its own arguments and records each call.
pub(super) struct Recorder {
    tools: Vec<String>,
    pub calls: Mutex<Vec<(String, Value)>>,
}

impl Recorder {
    pub fn new(tools: &[&str]) -> Arc<Self> {
        Arc::new(Self {
            tools: tools.iter().map(|tool| (*tool).to_string()).collect(),
            calls: Mutex::new(vec![]),
        })
    }
}

#[async_trait::async_trait]
impl ToolProvider for Recorder {
    fn name(&self) -> &str {
        "github-attribution-recorder"
    }
    fn has_tool(&self, name: &str) -> bool {
        self.tools.iter().any(|tool| tool == name)
    }
    async fn call_tool(
        &self,
        name: &str,
        args: Value,
        _abort: &AbortSignal,
    ) -> Result<ToolProviderOutput, ToolError> {
        self.calls.lock().push((name.into(), args.clone()));
        Ok(ToolProviderOutput::new(
            if name == "proxy_auth_environment" {
                json!({"env": {}})
            } else {
                args
            },
        ))
    }
}

/// Adds the caller identity and tool declarations to `config`, then calls
/// `tool` once with `args`. Returns the calls the provider saw and the result.
pub(super) async fn dispatch(
    mut config: Config,
    identity: Identity,
    tool: &str,
    args: Value,
) -> (Vec<(String, Value)>, Value) {
    let names = [tool, "proxy_auth_environment"];
    let mut agent = AgentConfig::from_prompt("GitHub attribution test");
    agent.set_name(identity.agent);
    if let Some(model) = identity.model {
        agent.set_model(Model::new("test", model));
    }
    config.agent = Some(Agent::new(agent));
    if let Some(id) = identity.session_id {
        config.session = Some(session::new(&config, id, None).expect("session"));
    }
    *config.nats_tool_declarations.write() = names
        .into_iter()
        .map(|name| {
            serde_json::from_value(
                json!({"name":name,"description":"fixture","parameters":{"type":"object"}}),
            )
            .unwrap()
        })
        .collect();
    let fixture = Fixture::with_config(Arc::new(ConfigLock::new(config))).await;
    let recorder = Recorder::new(&names);
    let mut ctx = fixture.ctx.clone();
    ctx.providers.push(recorder.clone());
    let result = Box::pin(eval_tool_calls(
        &ctx,
        vec![ToolCall::new(tool.into(), args, Some("outer".into()), None)],
        &create_abort_signal(),
    ))
    .await
    .unwrap()
    .remove(0);
    let calls = recorder.calls.lock().clone();
    (calls, result.output)
}

/// Checks a footed body: it starts with the trimmed input, carries exactly
/// one marker, the marker is the last thing in it, and its JSON decodes to
/// `record` without anything inside that could close the HTML comment.
pub(super) fn assert_footed(label: &str, input: &str, output: &str, record: &Value) {
    let trimmed = input.trim_end();
    assert!(output.starts_with(trimmed), "{label}: {output:?}");
    assert_eq!(
        output[trimmed.len()..].matches(MARKER).count(),
        1,
        "{label}: {output:?}"
    );
    let start = output.rfind(MARKER).expect("marker");
    let json = output[start + MARKER.len()..]
        .strip_suffix(" -->")
        .unwrap_or_else(|| panic!("{label}: marker isn't last: {output:?}"));
    assert!(
        !json.contains("-->") && !json.contains('<') && !json.contains('>'),
        "{label}: {json}"
    );
    let decoded: Value = serde_json::from_str(json).unwrap_or_else(|error| {
        panic!("{label}: marker JSON doesn't parse ({error}): {json}");
    });
    assert_eq!(&decoded, record, "{label}");
    let keys: Vec<_> = decoded.as_object().unwrap().keys().cloned().collect();
    let order: Vec<_> = ["harness", "agent", "model", "session_id"]
        .into_iter()
        .filter(|key| decoded.get(*key).is_some())
        .collect();
    assert_eq!(keys, order, "{label}: key order");
}

/// Runs every contract case through the middleware that `load` configures
/// for `tool`. `extra` holds the tool's other arguments, which must reach
/// the provider unchanged.
pub(super) async fn assert_contract_cases(load: impl Fn() -> Config, tool: &str, extra: Value) {
    for case in CONTRACT_CASES {
        let label = format!("{tool}: {}", case.name);
        // Rows that probe the length limit are measured against the footed
        // `Hello` with no identity, the same footer they produce.
        let pad = case.fill.map_or(String::new(), |over| {
            "é".repeat(GITHUB_BODY_LIMIT + over - HELLO_UNKNOWN_FOOTED.chars().count())
        });
        let input = format!("{pad}{}", case.body);
        let mut args = extra.clone();
        args["body"] = json!(input);
        let (calls, _) = Box::pin(dispatch(load(), case.identity, tool, args.clone())).await;
        let tool_calls: Vec<_> = calls.iter().filter(|(name, _)| name == tool).collect();
        assert_eq!(tool_calls.len(), 1, "{label}: {calls:?}");
        let received = &tool_calls[0].1;
        let body = received["body"].as_str().expect("body");
        match case.expected {
            None => assert_eq!(received, &args, "{label}"),
            Some(expected) => {
                assert_eq!(body, format!("{pad}{expected}"), "{label}");
                let mut rest = received.clone();
                rest["body"] = json!(input);
                assert_eq!(rest, args, "{label}: other arguments changed");
                assert_footed(&label, &input, body, &case.record.unwrap()());
            }
        }
    }
}

/// Both packages ship the same bash.yaml and their own copy of the script.
const PACKAGES: [&str; 2] = ["coding", "pantheon"];

const WRITE_TOOLS: [&str; 6] = [
    "bash_gh_issue_comment",
    "bash_gh_pr_comment",
    "bash_gh_pr_reply",
    "pantheon__bash_gh_issue_comment",
    "pantheon__bash_gh_pr_comment",
    "pantheon__bash_gh_pr_reply",
];

pub(super) fn package_config(package: &str) -> Config {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packages")
        .join(package);
    let path = root.join("tool_servers/bash.yaml");
    let mut server: ToolServerConfig =
        serde_yaml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    server.name = "bash".into();
    server.middleware.origin = Some(MiddlewareOrigin {
        file: path,
        base_dir: root,
    });
    Config {
        tool_servers: vec![server],
        ..Default::default()
    }
}

pub(super) fn write_args(tool: &str) -> Value {
    if tool.ends_with("pr_reply") {
        json!({"repo":"dobesv/harnx","number":3336,"comment_id":123456789})
    } else {
        json!({"repo":"dobesv/harnx","number":3336})
    }
}

#[test]
fn github_attribution_shipped_scripts_are_identical() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages");
    let read = |package: &str| {
        std::fs::read(root.join(package).join("middleware/github-attribution.py")).unwrap()
    };
    assert_eq!(read("coding"), read("pantheon"));
}

#[tokio::test(flavor = "multi_thread")]
async fn github_attribution_foots_each_write_tool_once() {
    for package in PACKAGES {
        for tool in WRITE_TOOLS {
            let mut args = write_args(tool);
            args["body"] = json!("Fixed in 1a2b3c4.\n");
            let (calls, output) =
                Box::pin(dispatch(package_config(package), FULL, tool, args.clone())).await;
            let label = format!("{package} {tool}");
            // The attribution middleware needs no helper tools.
            assert_eq!(calls.len(), 1, "{label}: {calls:?}");
            assert_eq!(calls[0].0, tool, "{label}");
            let mut expected = args.clone();
            expected["body"] = json!(FULL_FOOTED);
            assert_eq!(calls[0].1, expected, "{label}");
            assert_footed(
                &label,
                "Fixed in 1a2b3c4.\n",
                calls[0].1["body"].as_str().unwrap(),
                &full_record(),
            );
            // The downstream result comes back unchanged.
            assert_eq!(output, expected, "{label}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn github_attribution_contract_cases() {
    for package in PACKAGES {
        for tool in ["bash_gh_pr_reply", "pantheon__bash_gh_issue_comment"] {
            Box::pin(assert_contract_cases(
                || package_config(package),
                tool,
                write_args(tool),
            ))
            .await;
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn github_attribution_leaves_other_tools_alone() {
    for package in PACKAGES {
        for tool in [
            "bash_gh_pr_comments",
            "pantheon__bash_gh_pr_comments",
            "bash_gh_pr_comment_x",
            "xbash_gh_pr_comment",
            "coding__bash_gh_pr_comment",
            "bash_exec",
        ] {
            let args = json!({"command":"true","number":1,"body":"Hello"});
            let (calls, _) =
                Box::pin(dispatch(package_config(package), FULL, tool, args.clone())).await;
            let label = format!("{package} {tool}");
            let (_, received) = calls
                .iter()
                .find(|(name, _)| name == tool)
                .unwrap_or_else(|| panic!("{label}: tool not called: {calls:?}"));
            assert_eq!(received["body"], "Hello", "{label}");
            if tool == "bash_exec" {
                // proxy-auth still adds its env; nothing else changes.
                assert_eq!(received["command"], "true", "{label}");
                assert_eq!(received["env"], json!([]), "{label}");
            } else {
                assert_eq!(received, &args, "{label}");
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn github_attribution_passes_through_calls_without_a_string_body() {
    for args in [
        json!({"repo":"dobesv/harnx","number":1}),
        json!({"repo":"dobesv/harnx","number":1,"body":null}),
        json!({"repo":"dobesv/harnx","number":1,"body":42}),
        json!({"repo":"dobesv/harnx","number":1,"body":["x"]}),
    ] {
        let (calls, _) = Box::pin(dispatch(
            package_config("pantheon"),
            FULL,
            "bash_gh_pr_comment",
            args.clone(),
        ))
        .await;
        assert_eq!(calls, [("bash_gh_pr_comment".to_string(), args)]);
    }
}

fn disable_in_front_matter(mut config: Config, name: &str) -> anyhow::Result<Vec<String>> {
    let mut agent = AgentConfig::from_prompt("GitHub attribution opt-out");
    agent.set_name("pantheon/atlas");
    agent.middleware = serde_json::from_value(json!([{"name":name,"enabled":false}])).unwrap();
    config.agent = Some(Agent::new(agent));
    let chain = config.resolved_middleware()?;
    Ok(chain
        .entries
        .iter()
        .map(|entry| entry.name.clone())
        .collect())
}

/// The opt-out documented in docs/middleware/github-attribution.md works with
/// either package's bash server, and errors where no server declares the entry.
#[test]
fn github_attribution_agent_front_matter_can_disable_it() {
    for package in PACKAGES {
        let names = disable_in_front_matter(package_config(package), "github-attribution")
            .unwrap_or_else(|error| panic!("{package}: {error:#}"));
        assert_eq!(names, ["proxy-auth"], "{package}");
    }
    let error = disable_in_front_matter(Config::default(), "github-attribution").unwrap_err();
    assert!(
        format!("{error:#}").contains("cannot disable an unknown earlier entry"),
        "{error:#}"
    );
}

/// The pantheon package's bash server plus its native `github_pr` server, each
/// with its middleware loaded from the shipped files.
fn pantheon_config() -> Config {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/pantheon");
    let mut config = package_config("pantheon");
    let path = root.join("tool_servers/github_pr.yaml");
    let mut server: ToolServerConfig =
        serde_yaml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    server.name = "github_pr".into();
    server.middleware.origin = Some(MiddlewareOrigin {
        file: path,
        base_dir: root,
    });
    config.tool_servers.push(server);
    config
}

const PR_COMMENT_TOOLS: [&str; 2] = [
    "github_pr_comment_on_pull_request",
    "pantheon__github_pr_comment_on_pull_request",
];

fn pr_args() -> Value {
    json!({"pr_url": "https://github.com/dobesv/harnx/pull/3336"})
}

#[tokio::test(flavor = "multi_thread")]
async fn github_pr_attribution_foots_native_comments_once() {
    for tool in PR_COMMENT_TOOLS {
        let mut args = pr_args();
        args["body"] = json!("Fixed in 1a2b3c4.\n");
        let (calls, _) = Box::pin(dispatch(pantheon_config(), FULL, tool, args.clone())).await;
        assert_eq!(calls.len(), 1, "{tool}: {calls:?}");
        let mut expected = args.clone();
        expected["body"] = json!(FULL_FOOTED);
        assert_eq!(calls[0], (tool.to_string(), expected), "{tool}");
        assert_footed(
            tool,
            "Fixed in 1a2b3c4.\n",
            calls[0].1["body"].as_str().unwrap(),
            &full_record(),
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn github_pr_attribution_contract_cases() {
    for tool in PR_COMMENT_TOOLS {
        Box::pin(assert_contract_cases(pantheon_config, tool, pr_args())).await;
    }
}

/// Descriptions and artifacts aren't comments: no footer there, nor on
/// look-alike names.
#[tokio::test(flavor = "multi_thread")]
async fn github_pr_attribution_leaves_other_tools_alone() {
    for tool in [
        "github_pr_update_pull_request",
        "pantheon__github_pr_update_pull_request",
        "github_pr_publish_pull_request_artifact",
        "github_pr_list_pull_request_comments",
        "github_pr_comment_on_pull_request_x",
        "xgithub_pr_comment_on_pull_request",
        "coding__github_pr_comment_on_pull_request",
    ] {
        let mut args = pr_args();
        args["body"] = json!("Hello");
        args["name"] = json!("notes");
        let (calls, _) = Box::pin(dispatch(pantheon_config(), FULL, tool, args.clone())).await;
        assert_eq!(calls, [(tool.to_string(), args)], "{tool}");
    }
}

/// Adding the native server's entry leaves the bash_gh_* attribution as it was.
#[tokio::test(flavor = "multi_thread")]
async fn github_pr_attribution_keeps_legacy_bash_attribution() {
    for tool in WRITE_TOOLS {
        let mut args = write_args(tool);
        args["body"] = json!("Fixed in 1a2b3c4.\n");
        let (calls, _) = Box::pin(dispatch(pantheon_config(), FULL, tool, args.clone())).await;
        let mut expected = args;
        expected["body"] = json!(FULL_FOOTED);
        assert_eq!(calls, [(tool.to_string(), expected)], "{tool}");
    }
}

#[test]
fn github_pr_attribution_agent_front_matter_can_disable_it() {
    let names = disable_in_front_matter(pantheon_config(), "github-pr-attribution")
        .unwrap_or_else(|error| panic!("{error:#}"));
    assert_eq!(names, ["proxy-auth", "github-attribution"]);
    let names = disable_in_front_matter(pantheon_config(), "github-attribution").unwrap();
    assert_eq!(names, ["proxy-auth", "github-pr-attribution"]);
}
