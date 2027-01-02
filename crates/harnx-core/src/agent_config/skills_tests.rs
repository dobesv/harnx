use super::*;

const LISTS_TWO: &str = "---\nskills:\n  - name: first\n  - name: second\n---\nHi {{ who }}.";

fn skill(name: &str, text: &str) -> Skill {
    Skill {
        name: name.into(),
        package: None,
        description: String::new(),
        use_tools: vec!["fs_read".into()],
        text: text.into(),
    }
}

fn agent(markdown: &str) -> AgentConfig {
    let mut agent = AgentConfig::from_markdown("main", markdown).unwrap();
    agent.set_shared_variables([("who".to_string(), "there".to_string())].into());
    agent
}

#[test]
fn prompt_then_skills_in_list_order_then_tool_instructions() {
    let mut agent = agent(LISTS_TWO);
    agent.set_resolved_skills(vec![
        skill("first", "Keep {{ x }} {% raw"),
        skill("empty", ""),
        skill("second", "Second."),
    ]);
    let expected = "Hi there.\n\nKeep {{ x }} {% raw\n\nSecond.";
    assert_eq!(agent.system_text().unwrap(), expected);

    let mut tool: ToolDeclaration = serde_json::from_value(
        serde_json::json!({"name": "fs_read", "description": "d", "parameters": {}}),
    )
    .unwrap();
    tool.prompt = Some(crate::tool_prompt::ToolPrompt {
        server: "fs".into(),
        template: "Use fs.".into(),
        ..Default::default()
    });
    let with_tools = agent.system_text_with_tools(&[tool]).unwrap();
    assert_eq!(with_tools, format!("{expected}\n\nUse fs."));
}

#[test]
fn listed_skills_must_be_read_before_rendering() {
    let agent = agent(LISTS_TWO);
    for error in [
        agent.system_text().unwrap_err(),
        agent.system_text_with_tools(&[]).unwrap_err(),
    ] {
        assert!(error.to_string().contains("agent 'main'"), "{error}");
    }
}

#[test]
fn skills_survive_export_without_entering_use_tools() {
    let mut agent = agent(LISTS_TWO);
    agent.set_resolved_skills(vec![skill("first", "1"), skill("second", "2")]);
    assert_eq!(agent.use_tools(), None);

    let reparsed = AgentConfig::from_markdown("main", &agent.export().unwrap()).unwrap();
    assert_eq!(reparsed.skills(), agent.skills());
    assert_eq!(reparsed.use_tools(), None);
}

#[test]
fn patches_change_the_list_and_drop_what_was_read() {
    let mut agent = agent(
        "---\nskills: [{name: first}, {name: second}]\npatches: ['.skills |= map(select(.name != \"first\"))']\n---\nHi",
    );
    agent.set_resolved_skills(vec![skill("first", "1"), skill("second", "2")]);
    agent
        .apply_user_patches(&UserPrincipals::default())
        .unwrap();
    let names: Vec<_> = agent.skills().iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["second"]);
    assert!(agent.system_text().is_err());
}

#[test]
fn unknown_load_names_the_agent_and_skill() {
    let error =
        AgentConfig::from_markdown("main", "---\nskills: [{name: first, load: never}]\n---\nHi")
            .unwrap_err()
            .to_string();
    for part in ["agent 'main'", "skill 'first'", "never"] {
        assert!(error.contains(part), "{error}");
    }
}
