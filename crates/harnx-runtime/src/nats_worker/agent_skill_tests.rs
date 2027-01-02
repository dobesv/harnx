//! An agent's `skills` as the worker installs them for a session.

use super::agent_patch_tests::{
    developer_principals, make_tool_decl, outsider_principals, tool_server,
    tool_servers_for_activation, AgentFixture,
};
use super::daemon::install_session_metadata_agent;
use crate::config::{render_agent_dump, GlobalConfig};
use harnx_core::require_nextest;
use harnx_core::user_principals::UserPrincipals;

const HEADER: &str = "---\nmodel: openai:test-model\nuse_tools: [fs_read]\n";

fn open(front_matter: &str) -> AgentFixture {
    require_nextest();
    let fixture = AgentFixture::open(&format!("{HEADER}{front_matter}---\nAgent prompt.\n"));
    write_skill(
        &fixture,
        "deploy",
        "use_tools: [jira_search]\nallowed-tools: git_push\n",
        "Deploy {{ x }}.",
    );
    fixture
}

fn write_skill(fixture: &AgentFixture, name: &str, front_matter: &str, text: &str) {
    let dir = fixture.dir().join("skills").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\n{front_matter}---\n{text}\n"),
    )
    .unwrap();
}

/// A skill folder that fails whenever something reads it.
fn write_broken_skill(fixture: &AgentFixture) {
    let dir = fixture.dir().join("skills/broken");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("SKILL.md"), "no front matter").unwrap();
}

fn config(fixture: &AgentFixture) -> GlobalConfig {
    let config = fixture.global();
    {
        let mut guard = config.write();
        guard.tool_servers = ["fs", "jira", "git"].map(tool_server).into();
        guard
            .nats_tool_declarations
            .write()
            .extend(["fs_read", "jira_search", "git_push"].map(make_tool_decl));
    }
    config
}

/// What the model gets in a session of the fixture's agent.
#[derive(Debug)]
struct View {
    prompt: String,
    tools: Vec<String>,
    servers: Vec<String>,
}

fn view(fixture: &AgentFixture, user: &UserPrincipals) -> anyhow::Result<View> {
    let config = config(fixture);
    let metadata = fixture.metadata(user);
    let servers = tool_servers_for_activation(&config, &metadata);
    install_session_metadata_agent(&config, &metadata)?;
    let config = config.read();
    let agent = config.extract_agent();
    let tools = config.select_tools(&agent).unwrap_or_default();
    Ok(View {
        prompt: agent.system_text_with_tools(&tools)?,
        tools: tools.into_iter().map(|tool| tool.name).collect(),
        servers: servers.into_iter().map(|server| server.name).collect(),
    })
}

#[test]
fn an_always_skill_adds_its_text_and_tools() {
    let fixture = open("skills: [{name: deploy}]\n");
    // Not listed, so its folder is never read.
    write_broken_skill(&fixture);
    let view = view(&fixture, &developer_principals()).unwrap();
    assert_eq!(view.prompt, "Agent prompt.\n\nDeploy {{ x }}.");
    // `allowed-tools` grants nothing.
    assert_eq!(view.tools, ["fs_read", "jira_search"]);
    assert_eq!(view.servers, ["fs", "jira"]);
}

#[test]
fn an_agent_without_skills_is_unchanged() {
    let fixture =
        open("variables:\n  - name: team\n    description: Owning team\n    path: team.txt\n");
    std::fs::write(fixture.dir().join("agents/team.txt"), "platform\n").unwrap();
    let agent = fixture.dir().join("agents/tailored.md");
    let content = std::fs::read_to_string(&agent).unwrap();
    std::fs::write(&agent, content + "Team: {{ team }}\n").unwrap();
    insta::assert_debug_snapshot!(view(&fixture, &developer_principals()).unwrap(), @r#"
    View {
        prompt: "Agent prompt.\nTeam: platform\n",
        tools: [
            "fs_read",
        ],
        servers: [
            "fs",
        ],
    }
    "#);
}

#[test]
fn a_listed_broken_skill_fails_the_session_naming_agent_and_skill() {
    let fixture = open("skills: [{name: deploy}, {name: broken}]\n");
    write_broken_skill(&fixture);
    let error = view(&fixture, &developer_principals()).unwrap_err();
    // The outermost message alone has to name both.
    let error = error.to_string();
    assert!(
        error.contains("agent 'tailored'") && error.contains("skill 'broken'"),
        "{error}"
    );
}

const DEVELOPERS_ONLY: &str =
    "patches:\n  - 'if ($user.groups | index(\"developers\")) then . else .skills = [] end'\n";

#[test]
fn a_caller_patch_removes_a_skill_with_its_tools() {
    let fixture = open(&format!("skills: [{{name: deploy}}]\n{DEVELOPERS_ONLY}"));
    let developer = view(&fixture, &developer_principals()).unwrap();
    assert_eq!(developer.tools, ["fs_read", "jira_search"]);
    let outsider = view(&fixture, &outsider_principals()).unwrap();
    assert_eq!(outsider.prompt, "Agent prompt.");
    assert_eq!(outsider.tools, ["fs_read"]);
    assert_eq!(outsider.servers, ["fs"]);
}

#[test]
fn a_skill_a_patch_removes_is_never_read() {
    let fixture = open(&format!("skills: [{{name: broken}}]\n{DEVELOPERS_ONLY}"));
    write_broken_skill(&fixture);
    assert_eq!(
        view(&fixture, &outsider_principals()).unwrap().prompt,
        "Agent prompt."
    );
    view(&fixture, &developer_principals()).unwrap_err();
}

/// A frontend selects the agent without knowing what `patches` will remove.
#[test]
fn a_frontend_can_select_an_agent_with_a_broken_skill() {
    let fixture = open("skills: [{name: broken}]\n");
    write_broken_skill(&fixture);
    let config = fixture.global();
    config.write().use_agent_by_name("tailored").unwrap();
    assert_eq!(
        config.read().extract_agent().system_text().unwrap(),
        "Agent prompt."
    );
}

#[test]
fn a_frontend_previews_the_prompt_with_skills() {
    let fixture = open("skills: [{name: deploy}]\n");
    let config = fixture.global();
    config.write().use_agent_by_name("tailored").unwrap();
    assert_eq!(
        config.read().extract_agent().system_text().unwrap(),
        "Agent prompt.\n\nDeploy {{ x }}."
    );
}

/// The CLI and TUI select agents this way, not through `use_agent_by_name`.
#[tokio::test]
async fn use_agent_previews_the_prompt_with_skills() {
    let fixture = open("skills: [{name: deploy}]\n");
    let config = fixture.global();
    let abort = crate::utils::create_abort_signal();
    crate::config::Config::use_agent(&config, "tailored", None, abort)
        .await
        .unwrap();
    assert_eq!(
        config.read().extract_agent().system_text().unwrap(),
        "Agent prompt.\n\nDeploy {{ x }}."
    );
}

#[test]
fn the_agent_dump_includes_skills_and_reports_broken_ones() {
    let fixture = open("skills: [{name: deploy}]\n");
    let dump = render_agent_dump(&fixture.global().read(), "tailored").unwrap();
    assert!(dump.contains("Deploy {{ x }}."), "{dump}");

    let fixture = open("skills: [{name: broken}]\n");
    write_broken_skill(&fixture);
    let error = render_agent_dump(&fixture.global().read(), "tailored").unwrap_err();
    assert!(error.to_string().contains("skill 'broken'"), "{error}");
}
