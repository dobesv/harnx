//! `harnx prompt` with stdin as a pipe: prompt arguments must not wait for
//! the pipe to close, and a piped prompt without arguments still works.

use anyhow::{Context, Result};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::time::Duration;

use harnx::test_utils::interrupt::{
    spawn_prompt_with_piped_stdin, wait_for_exit, write_minimal_config,
};
use harnx::test_utils::mock_openai_server::{MockOpenAiScript, MockOpenAiServer, MockOpenAiTurn};

const TURN_BUDGET: Duration = Duration::from_secs(30);

fn nats_server_available(test: &str) -> bool {
    let available = std::process::Command::new("nats-server")
        .arg("--version")
        .output()
        .is_ok();
    if !available {
        eprintln!("nats-server unavailable; skipping {test}");
    }
    available
}

fn mock_reply(text: &str) -> Result<MockOpenAiServer> {
    MockOpenAiServer::start(MockOpenAiScript {
        turns: vec![MockOpenAiTurn {
            text_chunks: vec![text.to_string()],
            ..Default::default()
        }],
        ..Default::default()
    })
}

/// Waits for the turn and returns its stdout, failing with stderr attached.
fn finish_turn(child: &mut std::process::Child) -> Result<String> {
    let status = wait_for_exit(child, TURN_BUDGET)?;
    let mut stdout = String::new();
    let mut stderr = String::new();
    child
        .stdout
        .take()
        .context("stdout piped")?
        .read_to_string(&mut stdout)?;
    child
        .stderr
        .take()
        .context("stderr piped")?
        .read_to_string(&mut stderr)?;
    anyhow::ensure!(status.success(), "harnx exited with {status}: {stderr}");
    Ok(stdout)
}

fn requests_mention(mock: &MockOpenAiServer, needle: &str) -> bool {
    mock.get_request_log()
        .iter()
        .any(|request| request.to_string().contains(needle))
}

/// The caller (an agent's shell tool, CI, `ssh host harnx ...`) leaves stdin
/// open and never writes to it. With the prompt given as arguments, the turn
/// must run without waiting for EOF.
#[test]
fn prompt_arguments_do_not_wait_for_an_open_stdin_pipe() -> Result<()> {
    if !nats_server_available("prompt_arguments_do_not_wait_for_an_open_stdin_pipe") {
        return Ok(());
    }
    let mock = mock_reply("argument prompt reply")?;
    let tmp = tempfile::tempdir()?;
    let paths = write_minimal_config(tmp.path(), &format!("http://127.0.0.1:{}/v1", mock.port()))?;
    let harnx_bin = PathBuf::from(env!("CARGO_BIN_EXE_harnx"));

    let mut child =
        spawn_prompt_with_piped_stdin(&paths, &harnx_bin, &["--", "prompt from arguments"])?;
    let _open_stdin = child.stdin.take().context("stdin piped")?;
    let stdout = finish_turn(&mut child)?;

    assert!(stdout.contains("argument prompt reply"), "{stdout:?}");
    assert!(requests_mention(&mock, "prompt from arguments"));
    Ok(())
}

#[test]
fn piped_prompt_without_arguments_still_runs() -> Result<()> {
    if !nats_server_available("piped_prompt_without_arguments_still_runs") {
        return Ok(());
    }
    let mock = mock_reply("piped prompt reply")?;
    let tmp = tempfile::tempdir()?;
    let paths = write_minimal_config(tmp.path(), &format!("http://127.0.0.1:{}/v1", mock.port()))?;
    let harnx_bin = PathBuf::from(env!("CARGO_BIN_EXE_harnx"));

    let mut child = spawn_prompt_with_piped_stdin(&paths, &harnx_bin, &[])?;
    let mut stdin = child.stdin.take().context("stdin piped")?;
    stdin.write_all(b"prompt from stdin\n")?;
    drop(stdin);
    let stdout = finish_turn(&mut child)?;

    assert!(stdout.contains("piped prompt reply"), "{stdout:?}");
    assert!(requests_mention(&mock, "prompt from stdin"));
    Ok(())
}
