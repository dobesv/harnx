//! Package-authored assertions against the spec and prompt a worker loads.

use std::path::{Component, Path};
use std::sync::Arc;

use anyhow::{ensure, Context, Result};
use harnx_core::agent_config::{AgentConfig, AgentRole, AgentVariables};
use harnx_core::tool::ToolDeclaration;
use serde::{Deserialize, Deserializer};

use super::layout::files_with_extension;
use super::{parse_yaml, without_root, Code, ConfigLayout, Finding, LoadedAgent, Report};
use crate::config::agent::{resolve_session_variables, Agent};
use crate::config::Config;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentSpecSuite {
    agent: String,
    cases: Vec<AgentSpecCase>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentSpecCase {
    name: String,
    #[serde(default)]
    variables: AgentVariables,
    tool_inventory: Option<String>,
    expect: AgentSpecExpectations,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct AgentSpecExpectations {
    role: Option<AgentRole>,
    #[serde(deserialize_with = "present_compaction_agent")]
    compaction_agent: Option<Option<String>>,
    model_chain: Option<Vec<String>>,
    tools_include: Vec<String>,
    tools_exclude: Vec<String>,
    prompt_contains: Vec<String>,
    prompt_excludes: Vec<String>,
}

// An omitted assertion skips the check; YAML null checks for no compactor.
// qual:allow(test_quality, untested) reason: "serde calls this hook transitively; the CLI test checks an explicit null compactor"
fn present_compaction_agent<'de, D>(deserializer: D) -> Result<Option<Option<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    Option::deserialize(deserializer).map(Some)
}

pub(super) fn check_package_specs(
    layout: &ConfigLayout,
    config: Option<&Config>,
    agents: &[LoadedAgent],
    report: &mut Report,
) -> Result<()> {
    for package in &layout.packages {
        let dir = package.dir.join("agent_tests");
        for path in files_with_extension(&dir, "yaml")? {
            report.summary.files_checked += 1;
            let file = layout.relative(&path);
            match read_agent_suite(&path, &file) {
                Ok(suite) => {
                    let name = format!("{}/{}", package.name, suite.agent);
                    let agent = agents.iter().find(|agent| agent.name == name);
                    report.summary.agent_test_cases += suite.cases.len();
                    let findings = check_agent_suite(&dir, &name, &suite, config.zip(agent));
                    report.findings.extend(findings.into_iter().map(|finding| {
                        let message = without_root(&finding.message, &layout.root);
                        Finding { message, ..finding }.in_file(&file)
                    }));
                }
                Err(finding) => report.push(finding),
            }
        }
    }
    Ok(())
}

fn read_agent_suite(path: &Path, file: &Path) -> Result<AgentSpecSuite, Finding> {
    let content = std::fs::read_to_string(path).map_err(|error| {
        Finding::of(Code::ParseError, format!("cannot read: {error}")).in_file(file)
    })?;
    let (suite, _) = parse_yaml::<AgentSpecSuite>(file, &content)?;
    if suite.cases.is_empty() {
        return Err(Finding::of(
            Code::AgentTest,
            format!("agent '{}': expected at least one test case", suite.agent),
        )
        .in_file(file));
    }
    Ok(suite)
}

fn check_agent_suite(
    dir: &Path,
    name: &str,
    suite: &AgentSpecSuite,
    loaded: Option<(&Config, &LoadedAgent)>,
) -> Vec<Finding> {
    suite
        .cases
        .iter()
        .flat_map(|case| {
            let failures = loaded
                .context("cannot run the case because the agent or config did not load")
                .and_then(|(config, agent)| evaluate_agent_case(config, agent, dir, case))
                .unwrap_or_else(|error| vec![format!("{error:#}")]);
            failures.into_iter().map(move |message| {
                Finding::of(
                    Code::AgentTest,
                    format!("case {:?}, agent '{name}': {message}", case.name),
                )
            })
        })
        .collect()
}

fn evaluate_agent_case(
    config: &Config,
    loaded: &LoadedAgent,
    dir: &Path,
    case: &AgentSpecCase,
) -> Result<Vec<String>> {
    let mut agent = Agent::new(loaded.config.clone());
    resolve_session_variables(&mut agent, &case.variables).context("resolve agent variables")?;
    Config::resolve_agent_skills(&mut agent)?;

    let mut config = config.clone();
    // Config clones normally share the discovery cache. Give this case its
    // own advertisement snapshot before using the worker's tool selector.
    let declarations = read_tool_inventory(dir, case.tool_inventory.as_deref())?;
    config.nats_tool_declarations = Arc::new(declarations.into());
    let tools = config.select_tools(&agent).unwrap_or_default();
    let prompt = agent
        .system_text_with_tools(&tools)
        .context("render agent prompt")?;
    Ok(case.expect.failures(&agent, &tools, &prompt))
}

fn read_tool_inventory(dir: &Path, path: Option<&str>) -> Result<Vec<ToolDeclaration>> {
    let Some(path) = path else {
        return Ok(Vec::new());
    };
    let relative = Path::new(path);
    ensure!(
        !relative.as_os_str().is_empty()
            && relative
                .components()
                .all(|part| matches!(part, Component::Normal(_))),
        "tool_inventory {path:?} must be a relative path inside agent_tests"
    );
    let context = || format!("tool_inventory {path:?}");
    let root = dir.canonicalize().with_context(context)?;
    let file = dir.join(relative).canonicalize().with_context(context)?;
    ensure!(
        file.starts_with(root),
        "tool_inventory {path:?} is outside agent_tests"
    );
    let content = std::fs::read_to_string(file).with_context(context)?;
    let (tools, unknown) = parse_yaml(relative, &content)
        .map_err(|finding| anyhow::anyhow!(finding.message))
        .with_context(context)?;
    ensure!(
        unknown.is_empty(),
        "tool_inventory {path:?} has unknown fields: {}",
        unknown.join(", ")
    );
    Ok(tools)
}

impl AgentSpecExpectations {
    fn failures(
        &self,
        agent: &AgentConfig,
        tools: &[ToolDeclaration],
        prompt: &str,
    ) -> Vec<String> {
        let mut failures = self.spec_failures(agent);
        for (key, expected, present) in [
            ("tools_include", &self.tools_include, true),
            ("tools_exclude", &self.tools_exclude, false),
        ] {
            failures.extend(expect_membership(key, expected, present, |name| {
                tools.iter().any(|tool| tool.name == name)
            }));
        }
        failures.extend(self.prompt_failures(prompt));
        failures
    }

    fn spec_failures(&self, agent: &AgentConfig) -> Vec<String> {
        let mut failures = Vec::new();
        if let Some(role) = self.role {
            assert_equal(&mut failures, "role", role, agent.role);
        }
        if let Some(compactor) = &self.compaction_agent {
            assert_equal(
                &mut failures,
                "compaction_agent",
                compactor.as_deref(),
                agent.compaction_agent(),
            );
        }
        if let Some(chain) = &self.model_chain {
            let actual: Vec<&str> = agent
                .model_id()
                .into_iter()
                .chain(agent.model_fallbacks().iter().map(String::as_str))
                .collect();
            assert_equal(
                &mut failures,
                "model_chain",
                chain.iter().map(String::as_str).collect(),
                actual,
            );
        }
        failures
    }

    fn prompt_failures(&self, prompt: &str) -> Vec<String> {
        let prompt = prompt.replace("\r\n", "\n");
        [
            ("prompt_contains", &self.prompt_contains, true),
            ("prompt_excludes", &self.prompt_excludes, false),
        ]
        .into_iter()
        .flat_map(|(key, expected, present)| {
            expect_membership(key, expected, present, |text| {
                prompt.contains(&text.replace("\r\n", "\n"))
            })
        })
        .collect()
    }
}

fn assert_equal<T: PartialEq + std::fmt::Debug>(
    failures: &mut Vec<String>,
    key: &str,
    expected: T,
    actual: T,
) {
    if expected != actual {
        failures.push(format!("{key}: expected {expected:?}, got {actual:?}"));
    }
}

fn expect_membership(
    key: &str,
    expected: &[String],
    present: bool,
    contains: impl Fn(&str) -> bool,
) -> Vec<String> {
    let presence = if present { "present" } else { "absent" };
    expected
        .iter()
        .filter(|item| contains(item) != present)
        .map(|item| format!("{key}: expected {item:?} to be {presence}"))
        .collect()
}
