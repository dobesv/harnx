//! Operator calls run the middleware chain, so they must also start the
//! servers behind the chain's helper tools. Nothing here selects a `time`
//! tool except the middleware's own `tools:` list.
use super::*;

fn helper_middleware() -> Value {
    json!({
        "name": "clock",
        "match": "^fs_read$",
        "bash": "time_get_current_time --timezone UTC >/dev/null && next",
        "tools": ["time_get_current_time"],
        "on_error": "deny",
    })
}

impl Harness {
    /// Give the worker a second managed server that only middleware needs.
    fn add_time_server(&self) -> Result<()> {
        let time = binary("harnx-time-tools")?;
        let mut config = self.config.write();
        let mut server = config.tool_servers[0].clone();
        server.name = "time".into();
        server.command = time.to_string_lossy().into_owned();
        server.args = vec!["--name".into(), "time".into()];
        config.tool_servers.push(server);
        Ok(())
    }

    fn sample_path(&self) -> String {
        self.dir
            .path()
            .join("file with spaces.txt")
            .to_string_lossy()
            .into_owned()
    }

    async fn assert_reads_sample(&self, args: &[&str]) -> Result<()> {
        let output = self.json(args, true).await?;
        assert!(
            output.to_string().contains("complete CLI file output"),
            "args={args:?} output={output}"
        );
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cli_named_agent_calls_start_middleware_helper_servers() -> Result<()> {
    let Some(h) = Harness::start(true, false).await? else {
        return Ok(());
    };
    h.add_time_server()?;
    let header = json!({
        "model": "test:test-model",
        "use_tools": ["fs_read"],
        "middleware": [helper_middleware()],
    });
    std::fs::write(
        h.dir.path().join("agents/limited.md"),
        format!(
            "---\n{}---\nInspect files only.\n",
            serde_yaml::to_string(&header)?
        ),
    )?;

    let path = h.sample_path();
    let call_args = json!({ "path": path }).to_string();
    let agent = "limited@local";
    h.assert_reads_sample(&[
        "--agent", agent, "call", "tool", "fs_read", &call_args, "--json",
    ])
    .await?;
    let script = format!("fs_read --path {}", shell_words::quote(&path));
    h.assert_reads_sample(&["--agent", agent, "call", "bash", &script, "--json"])
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cli_agentless_calls_start_middleware_helper_servers() -> Result<()> {
    let Some(h) = Harness::start(true, false).await? else {
        return Ok(());
    };
    h.add_time_server()?;
    // Without an agent, the CLI process itself runs the chain.
    let config_path = h.dir.path().join("config.yaml");
    let mut config: Value = serde_yaml::from_str(&std::fs::read_to_string(&config_path)?)?;
    config["middleware"] = json!([helper_middleware()]);
    std::fs::write(&config_path, serde_yaml::to_string(&config)?)?;

    let call_args = json!({ "path": h.sample_path() }).to_string();
    h.assert_reads_sample(&["call", "tool", "fs_read", &call_args, "--json"])
        .await
}
