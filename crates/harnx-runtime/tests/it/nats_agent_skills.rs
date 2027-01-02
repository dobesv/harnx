//! An agent's skills keep applying to a session after `.set use_tools`, both on
//! the next request and when another worker resumes the session.

use crate::worker_principals_fixtures as fixtures;
use anyhow::Result;
use harnx_core::require_nextest;
use harnx_runtime::client::CompletionTokenUsage;
use harnx_runtime::nats_session_metadata::SessionOverrideUpdate;
use std::sync::Arc;
use tokio::sync::mpsc::UnboundedSender;

const SKILL_TOOL: &str = "beta_session_prompt";
const SET_TOOL: &str = "harnx_agent_session_history_read";

/// The system prompt and tool names of one model request.
type Request = (String, Vec<String>);

fn recording_call_fn(requests: UnboundedSender<Request>) -> harnx_runtime::agent_loop::AgentCallFn {
    Arc::new(move |input, config, _abort| {
        let messages = harnx_runtime::config::input::build_messages(input, config)
            .expect("build model messages");
        let tools = config.read().select_tools(input.agent());
        requests
            .send((
                messages[0].content.to_text(),
                tools
                    .unwrap_or_default()
                    .into_iter()
                    .map(|tool| tool.name)
                    .collect(),
            ))
            .expect("test is receiving");
        Box::pin(async { Ok(("ok".into(), None, vec![], CompletionTokenUsage::default())) })
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn skills_survive_set_use_tools_and_a_resume_on_another_worker() -> Result<()> {
    require_nextest();
    let Some(server) = crate::common::spawn_nats_server().await? else {
        eprintln!("skipping: nats-server not available");
        return Ok(());
    };
    let root = tempfile::tempdir()?;
    let config_dir = root.path().join("config");
    let _env = fixtures::setup_worker_env(server.url(), root.path())?;
    for (name, front_matter) in [("alpha", "skills: [{name: delegate}]\n"), ("beta", "")] {
        std::fs::write(
            config_dir.join(format!("agents/{name}.md")),
            format!("---\nmodel: openai:test-model\n{front_matter}---\nI am {name}.\n"),
        )?;
    }
    let skill = config_dir.join("skills/delegate");
    std::fs::create_dir_all(&skill)?;
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: delegate\nuse_tools: [beta_session_*]\n---\nDelegate to beta.\n",
    )?;

    let (config, client, js) = fixtures::worker_backend(root.path()).await?;
    let (sender, mut requests) = tokio::sync::mpsc::unbounded_channel();
    let start_worker = |name| {
        let call_fn = recording_call_fn(sender.clone());
        fixtures::spawn_worker(config.clone(), name, call_fn, &client)
    };
    let worker = start_worker("skills-first").await?;
    let session =
        fixtures::stamped_parent_session(client.clone(), js.clone(), "alpha", "skills").await?;
    let turn = async |prompt| -> Result<()> {
        let turn = session
            .clone()
            .with_external_admission()
            .run_turn(prompt, Arc::new(harnx_core::event::NullSink), None)
            .await?;
        anyhow::ensure!(turn.error.is_none(), "turn failed: {turn:?}");
        Ok(())
    };
    let assert_skill_applies = |(prompt, tools): &Request| {
        assert_eq!(prompt, "I am alpha.\n\nDelegate to beta.");
        assert!(tools.iter().any(|tool| tool == SKILL_TOOL), "{tools:?}");
    };

    turn("first").await?;
    let request = requests.recv().await.unwrap();
    assert_skill_applies(&request);
    assert!(!request.1.iter().any(|tool| tool == SET_TOOL));

    // What `.set use_tools` records for a session.
    session
        .metadata_store()
        .apply_override(
            session.storage_key(),
            SessionOverrideUpdate::UseTools(Some(vec![SET_TOOL.into()])),
        )
        .await?;
    turn("second").await?;
    let request = requests.recv().await.unwrap();
    assert_skill_applies(&request);
    assert!(request.1.iter().any(|tool| tool == SET_TOOL));

    worker.abort();
    let _ = worker.await;
    let worker = start_worker("skills-second").await?;
    turn("third").await?;
    let request = requests.recv().await.unwrap();
    assert_skill_applies(&request);
    assert!(request.1.iter().any(|tool| tool == SET_TOOL));

    worker.abort();
    let _ = worker.await;
    Ok(())
}
