//! Every shipped agent must load and render its prompt through the same code
//! the runtime uses at activation time.
//!
//! Resolving `variables: [{name, path}]` by hand in the test would only prove
//! the markdown files line up; it would not catch a caller that installs an
//! agent without running the resolver. So this test installs the packages into
//! a temp config dir and drives `resolve_variables` — the production path — for
//! each agent.

use std::{
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
};

use harnx_core::tool::ToolDeclaration;
use harnx_runtime::client::{retrieve_model, ModelType};
use harnx_runtime::config::agent::{load_with_qualified_name, resolve_variables};
use harnx_runtime::config::Config;

#[path = "support/shipped_model_policy.rs"]
mod shipped_model_policy;

const PACKAGES: [&str; 2] = ["pantheon", "coding"];

struct EnvVarGuard {
    key: &'static str,
    previous: Option<std::ffi::OsString>,
}

impl EnvVarGuard {
    fn set_path(key: &'static str, value: &Path) -> Self {
        let previous = std::env::var_os(key);
        // SAFETY: nextest gives each test its own process, so nothing else
        // mutates the environment concurrently.
        unsafe { std::env::set_var(key, value) };
        Self { key, previous }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        // SAFETY: see EnvVarGuard::set_path.
        unsafe {
            match &self.previous {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }
}

fn workspace_root() -> Option<PathBuf> {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .find(|ancestor| ancestor.join("packages").is_dir())
        .map(Path::to_path_buf)
}

/// Load an agent, resolve its variables, and render the prompt with tools.
fn render_agent_prompt(qualified_name: &str, tools: &[ToolDeclaration]) -> Result<String, String> {
    let agent_path = Config::agent_file(qualified_name);
    let mut agent = load_with_qualified_name(&agent_path, qualified_name)
        .map_err(|e| format!("{qualified_name}: failed to load: {e}"))?;
    resolve_variables(&mut agent)
        .map_err(|e| format!("{qualified_name}: failed to resolve variables: {e}"))?;
    agent
        .system_text_with_tools(tools)
        .map_err(|e| format!("{qualified_name}: failed to render prompt: {e}"))
}

/// Point `HARNX_CONFIG_DIR` at a temp dir whose `packages/` mirrors the
/// workspace's, so `Config::agent_file("pantheon/sisyphus")` resolves to the
/// real shipped agent.
fn install_packages(workspace_root: &Path) -> (tempfile::TempDir, EnvVarGuard) {
    let temp = tempfile::tempdir().expect("temp config dir");
    let packages_dir = temp.path().join("packages");
    fs::create_dir_all(&packages_dir).expect("create packages dir");
    for package in PACKAGES {
        let source = workspace_root.join("packages").join(package);
        let link = packages_dir.join(package);
        #[cfg(unix)]
        std::os::unix::fs::symlink(&source, &link).expect("link package into config dir");
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(&source, &link).expect("link package into config dir");
    }
    let guard = EnvVarGuard::set_path("HARNX_CONFIG_DIR", temp.path());
    (temp, guard)
}

fn agent_stems(agents_dir: &Path, failures: &mut Vec<String>) -> Vec<String> {
    let entries = match fs::read_dir(agents_dir) {
        Ok(entries) => entries,
        Err(error) => {
            failures.push(format!("{}: {error}", agents_dir.display()));
            return Vec::new();
        }
    };
    let mut stems: Vec<String> = entries
        .filter_map(|entry| match entry {
            Ok(entry) => {
                let path = entry.path();
                if path.is_file() && path.extension() == Some(OsStr::new("md")) {
                    path.file_stem()
                        .and_then(OsStr::to_str)
                        .map(ToOwned::to_owned)
                } else {
                    None
                }
            }
            Err(error) => {
                failures.push(format!("{}: {error}", agents_dir.display()));
                None
            }
        })
        .collect();
    stems.sort();
    stems
}

/// What one agent contributed to the run: how many `path:` variables it
/// resolved, and whether its prompt rendered.
#[derive(Default)]
struct AgentOutcome {
    file_backed_variables: usize,
    rendered: bool,
}

/// Every `path:` variable must come back with content. An empty value means
/// the resolver ran but did not actually read the file.
fn check_file_backed_variables(
    agent: &harnx_runtime::config::Agent,
    qualified_name: &str,
    failures: &mut Vec<String>,
) -> usize {
    let declared: Vec<&str> = agent
        .defined_variables()
        .iter()
        .filter(|variable| variable.path.is_some())
        .map(|variable| variable.name.as_str())
        .collect();
    for name in &declared {
        let resolved = agent.variables().get(*name).is_some_and(|v| !v.is_empty());
        if !resolved {
            failures.push(format!(
                "{qualified_name}: variable '{name}' declares a path but resolved to nothing"
            ));
        }
    }
    declared.len()
}

fn check_agent(qualified_name: &str, failures: &mut Vec<String>) -> AgentOutcome {
    let agent_path = Config::agent_file(qualified_name);
    let mut agent = match load_with_qualified_name(&agent_path, qualified_name) {
        Ok(agent) => agent,
        Err(error) => {
            failures.push(format!("{qualified_name}: {error:#}"));
            return AgentOutcome::default();
        }
    };
    if let Err(error) = resolve_variables(&mut agent) {
        failures.push(format!("{qualified_name}: {error:#}"));
        return AgentOutcome::default();
    }

    let file_backed_variables = check_file_backed_variables(&agent, qualified_name, failures);
    let rendered = match agent.system_text() {
        Ok(prompt) => {
            check_pr_grants(qualified_name, &agent, failures);
            check_prompt_fragments(qualified_name, &agent, &prompt, failures);
            true
        }
        Err(error) => {
            failures.push(format!("{qualified_name}: {error:#}"));
            false
        }
    };
    AgentOutcome {
        file_backed_variables,
        rendered,
    }
}

#[test]
fn agent_prompt_rendering_renders_all_shipped_agents() {
    // `install_packages` sets HARNX_CONFIG_DIR process-wide; the guards are
    // only sound because nextest runs each test in its own process.
    harnx_core::require_nextest();
    let Some(workspace_root) = workspace_root() else {
        // Published crates do not include workspace package assets.
        return;
    };
    let (_temp, _config_guard) = install_packages(&workspace_root);

    let mut failures = Vec::new();
    let mut file_backed_variables = 0usize;
    let mut rendered = 0usize;

    for package in PACKAGES {
        let agents_dir = workspace_root.join("packages").join(package).join("agents");
        for stem in agent_stems(&agents_dir, &mut failures) {
            let outcome = check_agent(&format!("{package}/{stem}"), &mut failures);
            file_backed_variables += outcome.file_backed_variables;
            rendered += usize::from(outcome.rendered);
        }
    }

    assert!(
        failures.is_empty(),
        "failed to load or render shipped agent prompts:\n{}",
        failures.join("\n")
    );
    assert!(rendered > 0, "no shipped agents were rendered");
    assert!(
        file_backed_variables > 0,
        "no shipped agent exercised a file-backed variable"
    );
}

const SHELL_EXECUTION_TOOLS: [&str; 4] =
    ["bash_spawn", "bash_status", "bash_wait", "bash_terminate"];

/// Check deployed guidance and tool grants on fully rendered activation prompts.
#[test]
fn rendered_shell_guidance_matches_agent_tool_eligibility() {
    harnx_core::require_nextest();
    let Some(workspace_root) = workspace_root() else {
        return;
    };
    let (_temp, _config_guard) = install_packages(&workspace_root);
    let config = Config::default();
    *config.nats_tool_declarations.write() = tool_declarations(SHELL_EXECUTION_TOOLS);
    for package in PACKAGES {
        let agents_dir = workspace_root.join("packages").join(package).join("agents");
        let mut failures = Vec::new();
        let stems = agent_stems(&agents_dir, &mut failures);
        assert!(
            failures.is_empty(),
            "{}: {failures:?}",
            agents_dir.display()
        );
        for stem in stems {
            let name = format!("{package}/{stem}");
            let agent = load_with_qualified_name(&Config::agent_file(&name), &name)
                .unwrap_or_else(|error| panic!("{name}: {error}"));
            let tools = config.select_tools(&agent).unwrap_or_default();
            let prompt = render_agent_prompt(&name, &tools)
                .unwrap_or_else(|error| panic!("{name}: {error}"));
            for tool in SHELL_EXECUTION_TOOLS {
                let available = tools.iter().any(|declaration| declaration.name == tool);
                assert_eq!(
                    prompt.contains(tool),
                    available,
                    "{name}: guidance for {tool} disagrees with tool selection"
                );
            }
        }
    }
}

fn check_pr_grants(name: &str, agent: &harnx_runtime::config::Agent, failures: &mut Vec<String>) {
    let grants = agent.use_tools().unwrap_or_default();
    // The four PR roles exercise their individual permissions in YAML.
    if !matches!(
        name,
        "pantheon/atlas" | "pantheon/sisyphus" | "pantheon/pytheas" | "pantheon/aristarchus"
    ) && grants.iter().any(|t| t.contains("github_pr_"))
    {
        failures.push(format!("{name}: unexpected GitHub PR grant"));
    }
}

// Check the composition of deployed prompts independently of the wording in
// each file. Conditional fragments are exercised by package agent_tests.
fn check_prompt_fragments(
    name: &str,
    agent: &harnx_runtime::config::Agent,
    prompt: &str,
    failures: &mut Vec<String>,
) {
    if prompt.contains("{{") || prompt.contains("{%") {
        failures.push(format!("{name}: unexpanded template in rendered prompt"));
    }
    for (variable, fragment) in agent.variables() {
        if (variable.ends_with("_core")
            || matches!(
                variable.as_str(),
                "shell_execution"
                    | "review_read_only"
                    | "review_records"
                    | "policy_test_coverage"
                    | "compaction_progress_check"
                    | "pr_watch"
            ))
            && prompt.matches(fragment.trim()).count() != 1
        {
            failures.push(format!("{name}: expected one rendered copy of {variable}"));
        }
    }
}

async fn check_agent_models(config: &Config, qualified_name: &str) -> (usize, Vec<String>) {
    let agent_path = Config::agent_file(qualified_name);
    let agent = match load_with_qualified_name(&agent_path, qualified_name) {
        Ok(agent) => agent,
        Err(error) => return (0, vec![format!("{qualified_name}: {error:#}")]),
    };
    let model_ids: Vec<_> = agent
        .model_id()
        .into_iter()
        .chain(agent.model_fallbacks().iter().map(String::as_str))
        .collect();
    let mut checked = 0;
    let mut failures = Vec::new();
    for model_id in &model_ids {
        checked += 1;
        if let Err(error) = check_model_metadata(config, model_id) {
            failures.push(format!("{qualified_name}: {error}"));
        }
    }
    if let Err(error) = shipped_model_policy::check_chain(config, &model_ids) {
        failures.push(format!("{qualified_name}: {error:#}"));
    }
    if let Err(error) = shipped_model_policy::check_single_provider_fallbacks(config, &agent).await
    {
        failures.push(format!("{qualified_name}: {error:#}"));
    }
    (checked, failures)
}

fn check_model_metadata(config: &Config, model_id: &str) -> Result<(), String> {
    let model = retrieve_model(&config.clients, model_id, ModelType::Chat)
        .map_err(|error| format!("model {model_id} does not resolve: {error:#}"))?;
    if model.max_input_tokens().is_none() || !model.supports_tool_use() {
        return Err(format!(
            "{model_id} lost its catalog limits or tool capabilities"
        ));
    }
    if model.real_name().starts_with("gpt-") && model.endpoint() != Some("responses") {
        return Err(format!("{model_id} lost its Responses endpoint metadata"));
    }
    Ok(())
}

#[tokio::test]
async fn shipped_agent_models_resolve_with_required_endpoint_metadata() {
    harnx_core::require_nextest();
    let Some(workspace_root) = workspace_root() else {
        return;
    };
    let (temp, _config_guard) = install_packages(&workspace_root);
    let config = Config::load_from_file(&temp.path().join("config.yaml"))
        .expect("load package client configs");
    let mut failures = Vec::new();
    let mut checked = 0usize;

    for package in PACKAGES {
        let agents_dir = workspace_root.join("packages").join(package).join("agents");
        for stem in agent_stems(&agents_dir, &mut failures) {
            let qualified_name = format!("{package}/{stem}");
            let (agent_checked, agent_failures) =
                check_agent_models(&config, &qualified_name).await;
            checked += agent_checked;
            failures.extend(agent_failures);
        }
    }

    assert!(
        checked > 0,
        "no shipped agent model references were checked"
    );
    assert!(
        failures.is_empty(),
        "invalid shipped agent model references:\n{}",
        failures.join("\n")
    );
}

#[tokio::test]
async fn optional_zai_patch_prefers_direct_glm_and_retains_bedrock() {
    harnx_core::require_nextest();
    let Some(root) = workspace_root() else {
        return;
    };
    let (temp, _guard) = install_packages(&root);
    for package in PACKAGES {
        fs::copy(
            root.join("packages")
                .join(package)
                .join("zai.patch.example.yaml"),
            temp.path()
                .join("packages")
                .join(format!("{package}.patch.yaml")),
        )
        .unwrap();
    }
    let config = Config::load_from_file(&temp.path().join("config.yaml")).unwrap();
    for (name, expected) in [
        ("pantheon/arachne", true),
        ("pantheon/mnemosyne", true),
        ("pantheon/atlas", true),
        ("coding/coder", true),
        ("coding/compact-coder", false),
    ] {
        let agent = load_with_qualified_name(&Config::agent_file(name), name).unwrap();
        let ids: Vec<_> = agent
            .model_id()
            .into_iter()
            .chain(agent.model_fallbacks().iter().map(String::as_str))
            .collect();
        let direct = ids.iter().position(|id| id.ends_with("/zai:glm-5.3"));
        assert_eq!(direct.is_some(), expected, "{name}: {ids:?}");
        if let Some(index) = direct {
            assert!(
                ids[index + 1].ends_with("/bedrock:us.zai.glm-5.3"),
                "{name}: {ids:?}"
            );
        }
        let (_, failures) = check_agent_models(&config, name).await;
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }
}

// The local spec denies both write tools. Deployments can add either through
// a patch, so exercise the template with tool sets the stock selector filters out.
#[test]
fn aristarchus_renders_only_the_available_posting_tools() {
    harnx_core::require_nextest();
    let Some(root) = workspace_root() else { return };
    let (_temp, _guard) = install_packages(&root);
    let publish = "github_pr_publish_pull_request_artifact";
    let comment = "github_pr_comment_on_pull_request";
    for available in [vec![publish], vec![comment], vec![publish, comment]] {
        let tools = tool_declarations(available.iter().copied());
        let prompt = render_agent_prompt("pantheon/aristarchus", &tools).unwrap();
        for tool in [publish, comment] {
            assert_eq!(
                prompt.contains(tool),
                available.contains(&tool),
                "{available:?}: {tool}"
            );
        }
    }
}

fn tool_declarations<'a>(names: impl IntoIterator<Item = &'a str>) -> Vec<ToolDeclaration> {
    names
        .into_iter()
        .map(|name| ToolDeclaration {
            coalesce: None,
            prompt: None,
            name: name.to_string(),
            description: "advertised tool".to_string(),
            parameters: Default::default(),
            mcp_tool_name: None,
            mcp_server_name: None,
            call_template: None,
            result_template: None,
            idempotent_hint: None,
            read_only_hint: None,
            kind: None,
        })
        .collect()
}

// The group shares a read-only review policy while retaining write access
// to the review's plan notes. Check all consumers together.
#[test]
fn review_agents_can_record_findings() {
    harnx_core::require_nextest();
    let Some(root) = workspace_root() else { return };
    let (_temp, _guard) = install_packages(&root);
    for name in [
        "aristarchus",
        "pytheas",
        "calliope",
        "euterpe",
        "thalia",
        "terpsichore",
        "urania",
        "melpomene",
        "polyhymnia",
        "erato",
        "nemesis",
        "opis",
        "tyche",
        "laocoon",
        "minos",
        "rhadamanthus",
        "aeacus",
    ] {
        let qualified = ["pantheon", name].join("/");
        let mut agent =
            load_with_qualified_name(&Config::agent_file(&qualified), &qualified).unwrap();
        resolve_variables(&mut agent).unwrap();
        assert!(
            agent.variables().contains_key("review_records"),
            "{qualified}"
        );
        if !matches!(name, "aristarchus" | "pytheas") {
            assert!(
                agent.variables().contains_key("review_read_only"),
                "{qualified}"
            );
        }
        let tools = agent.use_tools().expect("reviewer tools");
        for required in ["plans_get_note", "plans_add_note", "plans_update_note"] {
            assert!(
                tools.iter().any(|t| t == required),
                "{qualified}: {required}"
            );
        }
    }
}

/// What an agent's config and rendered prompt say about self-compaction.
#[derive(Debug, Clone, Copy, PartialEq)]
struct SelfCompactionSetup {
    notice_tokens: Option<usize>,
    hard_threshold: Option<usize>,
    compact_tool: bool,
    history_tool: bool,
    rubric_count: usize,
}

impl SelfCompactionSetup {
    /// The opted-in agents need every piece, each with its own hard threshold.
    /// Other agents must not have the notice, the compact tool or the rubric;
    /// their hard threshold and history tool are their own business, so those
    /// are copied through.
    fn expected_for(&self, stem: &str) -> Self {
        let hard_threshold = match stem {
            // Coeus, Daedalus and Techne synthesize research they have to
            // hold in view at once, so an automatic compaction in the middle
            // of that sends them back to fetch the same research again. Their
            // backstop sits far above the notice so that they compact at a
            // point they chose.
            "coeus" | "daedalus" | "hephaestus" | "techne" => Some(600_000),
            // Iris tends to work on past the first notice, so its backstop
            // sits closer to the notice threshold. Atlas and Sisyphus get the
            // same backstop because orchestrator sessions are the longest.
            "atlas" | "iris" | "sisyphus" => Some(300_000),
            "pytheas" => Some(800_000),
            _ => None,
        };
        if hard_threshold.is_some() {
            return Self {
                notice_tokens: Some(180_000),
                hard_threshold,
                compact_tool: true,
                history_tool: true,
                rubric_count: 1,
            };
        }
        Self {
            notice_tokens: None,
            compact_tool: false,
            rubric_count: 0,
            ..*self
        }
    }
}

/// Atlas, Coeus, Daedalus, Hephaestus, Iris, Pytheas, Sisyphus and Techne opt in
/// to agent-driven compaction: the soft notice threshold, their hard threshold,
/// both tools, and the shared rubric rendered exactly once. No other Pantheon
/// agent has any of it.
#[test]
fn self_compaction_rollout_covers_only_opted_in_agents() {
    harnx_core::require_nextest();
    let Some(workspace_root) = workspace_root() else {
        return;
    };
    let (_temp, _config_guard) = install_packages(&workspace_root);
    let agents_dir = workspace_root.join("packages/pantheon/agents");
    let rubric = fs::read_to_string(agents_dir.join("shared/self-compaction.md"))
        .expect("read self-compaction rubric");
    let mut failures = Vec::new();

    for stem in agent_stems(&agents_dir, &mut failures) {
        let qualified_name = format!("pantheon/{stem}");
        let agent_path = Config::agent_file(&qualified_name);
        let agent = load_with_qualified_name(&agent_path, &qualified_name)
            .unwrap_or_else(|error| panic!("failed to load {qualified_name}: {error}"));
        let tools = agent.use_tools().unwrap_or_default();
        let has_tool = |name: &str| tools.iter().any(|tool| tool == name);
        let prompt = render_agent_prompt(&qualified_name, &[])
            .unwrap_or_else(|error| panic!("failed to render {qualified_name}: {error}"));
        let observed = SelfCompactionSetup {
            notice_tokens: agent.compact_notice_tokens(),
            hard_threshold: agent.compress_threshold(),
            compact_tool: has_tool("harnx_agent_session_compact"),
            history_tool: has_tool("harnx_agent_session_history_read"),
            rubric_count: prompt.matches(rubric.trim()).count(),
        };
        let expected = observed.expected_for(&stem);
        if observed != expected {
            failures.push(format!(
                "{qualified_name}: got {observed:?}, expected {expected:?}"
            ));
        }
    }

    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Rendered text of every compaction agent: Pantheon and coding agents through
/// the production variable resolver (so the shared include is expanded), the
/// example agent from its path.
fn rendered_compaction_prompts(workspace_root: &Path) -> Vec<(String, String)> {
    let mut prompts = Vec::new();
    for package in PACKAGES {
        let agents_dir = workspace_root.join("packages").join(package).join("agents");
        let mut failures = Vec::new();
        for stem in agent_stems(&agents_dir, &mut failures) {
            if !stem.starts_with("compact-") {
                continue;
            }
            let qualified_name = format!("{package}/{stem}");
            let prompt = render_agent_prompt(&qualified_name, &[])
                .unwrap_or_else(|error| panic!("failed to render {qualified_name}: {error}"));
            prompts.push((qualified_name, prompt));
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }
    let example = workspace_root.join("example_config/agents/example-compaction-agent.md");
    let mut agent = load_with_qualified_name(&example, "example-compaction-agent")
        .expect("load example compaction agent");
    resolve_variables(&mut agent).expect("resolve example compaction agent variables");
    let prompt = agent
        .system_text()
        .expect("render example compaction agent");
    prompts.push(("example-compaction-agent".to_string(), prompt));
    prompts
}

/// Check that the rendered compactor includes the shared sections once and in order.
#[test]
fn compaction_prompts_contain_progress_check() {
    harnx_core::require_nextest();
    let Some(workspace_root) = workspace_root() else {
        return;
    };
    let (_temp, _config_guard) = install_packages(&workspace_root);
    let prompts = rendered_compaction_prompts(&workspace_root);
    assert!(!prompts.is_empty(), "no compaction prompts were rendered");
    for (name, prompt) in &prompts {
        assert!(
            !prompt.contains("{{") && !prompt.contains("{%"),
            "{name}: unresolved prompt template marker"
        );
        let sections: Vec<_> = prompt
            .lines()
            .filter(|line| matches!(*line, "## Progress check" | "## Sources worth reloading"))
            .collect();
        assert_eq!(
            sections,
            ["## Progress check", "## Sources worth reloading"],
            "{name}: expected each shared compaction section once and in order"
        );
    }
}

/// Orchestrators can run for many hours without new user input.
const ORCHESTRATOR_COMPACTION_AGENTS: [&str; 3] =
    ["pantheon/atlas", "pantheon/sisyphus", "pantheon/daedalus"];

/// Implementers get a higher allowance for long autonomous turns.
const LONG_RUNNING_COMPACTION_AGENTS: [&str; 4] = [
    "pantheon/iris",
    "pantheon/hephaestus",
    "pantheon/plato",
    "coding/coder",
];

/// `max_compactions_without_input` for every other agent.
const DEFAULT_COMPACTION_LIMIT: usize = 20;
const LONG_RUNNING_COMPACTION_LIMIT: usize = 30;
const ORCHESTRATOR_COMPACTION_LIMIT: usize = 50;

/// Every shipped agent that compacts also sets `max_compactions_without_input`:
/// 50 for orchestrators, 30 for long-running implementers, and 20 for the rest.
/// Self-compaction counts toward the limit, so an agent that can compact itself
/// needs one even without a `compaction_agent`.
#[test]
fn shipped_agents_with_compaction_agent_set_compaction_limit() {
    harnx_core::require_nextest();
    let Some(workspace_root) = workspace_root() else {
        return;
    };
    let mut checked = Vec::new();
    let mut failures = Vec::new();
    for package in PACKAGES {
        let agents_dir = workspace_root.join("packages").join(package).join("agents");
        for stem in agent_stems(&agents_dir, &mut failures) {
            let qualified_name = format!("{package}/{stem}");
            let agent =
                load_with_qualified_name(&agents_dir.join(format!("{stem}.md")), &qualified_name)
                    .unwrap_or_else(|error| panic!("{qualified_name}: failed to load: {error}"));
            check_compaction_limit(&qualified_name, &agent, &mut checked, &mut failures);
        }
    }
    let example = workspace_root.join("example_config/agents/example-agent.md");
    let agent = load_with_qualified_name(&example, "example-agent").expect("load example agent");
    check_compaction_limit("example-agent", &agent, &mut checked, &mut failures);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert!(!checked.is_empty(), "no compacting agents were checked");
}

fn check_compaction_limit(
    qualified_name: &str,
    agent: &harnx_runtime::config::Agent,
    checked: &mut Vec<String>,
    failures: &mut Vec<String>,
) {
    let self_compacts = agent.compact_notice_tokens().is_some()
        || agent
            .use_tools()
            .unwrap_or_default()
            .iter()
            .any(|tool| tool == "harnx_agent_session_compact");
    if agent.compaction_agent().is_none() && !self_compacts {
        return;
    }
    checked.push(qualified_name.to_string());
    let expected = if ORCHESTRATOR_COMPACTION_AGENTS.contains(&qualified_name) {
        ORCHESTRATOR_COMPACTION_LIMIT
    } else if LONG_RUNNING_COMPACTION_AGENTS.contains(&qualified_name) {
        LONG_RUNNING_COMPACTION_LIMIT
    } else {
        DEFAULT_COMPACTION_LIMIT
    };
    match agent.max_compactions_without_input() {
        Some(actual) if actual == expected => {}
        actual => failures.push(format!(
            "{qualified_name}: expected max_compactions_without_input {expected}, got {actual:?}"
        )),
    }
}

/// Every session tool name the pantheon worker registers per configured agent,
/// spelled the way the provider exposes them to same-package agents.
const SESSION_TOOL_SUFFIXES: [&str; 6] = [
    "session_new",
    "session_prompt",
    "session_send",
    "session_wait",
    "session_load",
    "session_cancel",
];

/// Each delegation target must have the asynchronous follow-up tools.
#[test]
fn shipped_delegation_targets_support_async_follow_up() {
    harnx_core::require_nextest();
    let Some(root) = workspace_root() else { return };
    let (_temp, _guard) = install_packages(&root);
    let mut failures = Vec::new();
    let agents = agent_stems(&root.join("packages/pantheon/agents"), &mut failures);
    assert!(failures.is_empty(), "{failures:?}");

    // Advertise every target independently of the caller's grants, as a worker does.
    let names: Vec<_> = agents
        .iter()
        .flat_map(|stem| SESSION_TOOL_SUFFIXES.map(|suffix| format!("{stem}_{suffix}")))
        .collect();
    let config = Config::default();
    *config.nats_tool_declarations.write() = tool_declarations(names.iter().map(String::as_str));

    let mut checked = 0;
    for stem in agents {
        let name = format!("pantheon/{stem}");
        let mut agent = load_with_qualified_name(&Config::agent_file(&name), &name).unwrap();
        resolve_variables(&mut agent).unwrap();
        let grants = agent.use_tools().unwrap_or_default();
        let targets: Vec<_> = grants
            .iter()
            .filter_map(|tool| tool.strip_suffix("_session_prompt"))
            .collect();
        let Some(policy) = agent
            .defined_variables()
            .iter()
            .find(|variable| variable.path.as_deref() == Some("shared/async-delegation.md"))
        else {
            assert!(targets.is_empty(), "{name}: missing delegation policy");
            continue;
        };
        let tools = config.select_tools(&agent).expect("delegation tools");
        for target in targets {
            for action in ["prompt", "send", "wait", "load"] {
                let expected = format!("{target}_session_{action}");
                assert!(
                    tools.iter().any(|t| t.name == expected),
                    "{name}: missing {expected}"
                );
            }
            checked += 1;
        }
        for tool in tools.iter().filter(|t| t.name.ends_with("_session_cancel")) {
            assert!(
                grants.contains(&tool.name),
                "{name}: unrequested {}",
                tool.name
            );
        }
        let prompt = agent
            .system_text_with_tools(&tools)
            .expect("render with session tools");
        let policy = &agent.variables()[&policy.name];
        assert_eq!(
            prompt.matches(policy.trim()).count(),
            1,
            "{name}: async policy"
        );
    }
    assert!(checked > 0, "no delegation targets exercised");
}
