//! A lifecycle hook whose command is not installed must say so on the
//! terminal, across the worker process and the broker, without stopping the turn.

use anyhow::{Context, Result};
use std::path::PathBuf;
use std::time::Duration;

use harnx::test_utils::interrupt::{
    spawn_prompt_with_piped_stdin, wait_for_exit, write_minimal_config,
};
use harnx::test_utils::mock_openai_server::{MockOpenAiScript, MockOpenAiServer, MockOpenAiTurn};

const TURN_BUDGET: Duration = Duration::from_secs(60);

#[test]
fn missing_hook_command_warns_on_stderr_and_the_turn_completes() -> Result<()> {
    if std::process::Command::new("nats-server")
        .arg("--version")
        .output()
        .is_err()
    {
        eprintln!("nats-server unavailable; skipping hook failure test");
        return Ok(());
    }
    let mock = MockOpenAiServer::start(MockOpenAiScript {
        turns: vec![MockOpenAiTurn {
            text_chunks: vec!["turn completed".to_string()],
            ..Default::default()
        }],
        ..Default::default()
    })?;
    let tmp = tempfile::tempdir()?;
    let paths = write_minimal_config(tmp.path(), &format!("http://127.0.0.1:{}/v1", mock.port()))?;
    let config_path = paths.harnx_config_dir.join("config.yaml");
    let mut config = std::fs::read_to_string(&config_path)?;
    config.push_str("hooks:\n");
    let events = ["SessionStart", "UserPromptSubmit", "Stop"];
    for event in events {
        config.push_str(&format!(
            "  {event}:\n    - name: broken-{event}\n      bash: harnx-missing-{event}-command\n"
        ));
    }
    std::fs::write(&config_path, config)?;

    let mut child = spawn_prompt_with_piped_stdin(
        &paths,
        &PathBuf::from(env!("CARGO_BIN_EXE_harnx")),
        &["--", "hello"],
    )?;
    let status = wait_for_exit(&mut child, TURN_BUDGET)?;
    let output = child.wait_with_output().context("collect output")?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(status.success(), "{status}: {stderr}");
    assert!(stdout.contains("turn completed"), "{stdout:?}");
    for event in events {
        let warnings = stderr
            .lines()
            .filter(|line| line.contains(&format!("broken-{event}")))
            .collect::<Vec<_>>();
        assert_eq!(warnings.len(), 1, "{event}: {stderr}");
        assert!(
            warnings[0].contains(&format!("harnx-missing-{event}-command")),
            "{event}: {stderr}"
        );
    }
    Ok(())
}
