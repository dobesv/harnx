//! Standalone invocation against the pinned SDK's real stdio server.
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::{
    fs::{File, OpenOptions, TryLockError},
    path::{Path, PathBuf},
    process::Output,
    time::Duration,
};
use tokio::process::Command;

#[cfg(unix)]
mod descendant_cleanup;

const DEADLINE: Duration = Duration::from_secs(60);

fn sibling_binary(name: &str) -> PathBuf {
    let path = PathBuf::from(env!("CARGO_BIN_EXE_harnx-mcp-bridge"))
        .parent()
        .expect("workspace binaries directory")
        .join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    assert!(
        path.is_file(),
        "build workspace first: {} is missing",
        path.display()
    );
    path
}

fn mixed_result(is_error: bool) -> Value {
    json!({
        "content":[
            {"type":"text","text":"plain text with spaces and \"quotes\""},
            {"type":"image","data":"AA==","mimeType":"image/png"},
            {"type":"audio","data":"AA==","mimeType":"audio/wav"},
            {"type":"resource_link","uri":"file:///fixture-link","name":"fixture","mimeType":"text/plain"},
            {"type":"resource","resource":{"uri":"file:///embedded","mimeType":"text/plain","text":"embedded content"}}
        ],
        "structuredContent":{"nested":{"values":[1,null,{"quote":"\""}]},"ok":!is_error},
        "_meta":{"fixture":"direct-call","nested":{"retained":true}},
        "isError":is_error
    })
}

pub(crate) struct Fixture {
    dir: tempfile::TempDir,
    script: PathBuf,
    spawn_log: PathBuf,
    request_log: PathBuf,
    lifetime_lock: PathBuf,
    gate: PathBuf,
}

impl Fixture {
    pub(crate) fn new(overrides: Value) -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let script = dir.path().join("script.yaml");
        // `legacy: true` pins the mock to the pre-2026-07-28 revisions so the
        // bridge's discover-first lifecycle falls back to `initialize` — the
        // handshake these legacy-sequence tests assert. The modern flow has
        // its own test that overrides this to false.
        let mut body = json!({"tools":[{"name":"mixed_tool","description":"deterministic result"}],"responses":["legacy text"],"legacy":true});
        body.as_object_mut()
            .unwrap()
            .extend(overrides.as_object().unwrap().clone());
        // JSON is YAML; the existing mock loads this with serde_yaml and rmcp types.
        std::fs::write(&script, serde_json::to_vec(&body)?)?;
        Ok(Self {
            script,
            spawn_log: dir.path().join("child.pid"),
            request_log: dir.path().join("requests.jsonl"),
            lifetime_lock: dir.path().join("child.lock"),
            gate: dir.path().join("start.gate"),
            dir,
        })
    }

    /// The mock server's argv, for an in-process `BridgeToolset`.
    pub(crate) fn child_argv(&self) -> Vec<String> {
        let mut argv = vec![sibling_binary("harnx-mock-mcp")
            .to_string_lossy()
            .into_owned()];
        for (flag, path) in [
            ("--script", &self.script),
            ("--spawn-log", &self.spawn_log),
            ("--request-log", &self.request_log),
            ("--lifetime-lock", &self.lifetime_lock),
        ] {
            argv.push(flag.into());
            argv.push(path.to_string_lossy().into_owned());
        }
        argv
    }

    pub(crate) fn command(&self, flags: &[&str], gated: bool) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_harnx-mcp-bridge"));
        command
            .args(flags)
            .arg("--")
            .arg(sibling_binary("harnx-mock-mcp"))
            .arg("--script")
            .arg(&self.script)
            .arg("--spawn-log")
            .arg(&self.spawn_log)
            .arg("--request-log")
            .arg(&self.request_log)
            .arg("--lifetime-lock")
            .arg(&self.lifetime_lock)
            .arg("--linger");
        if gated {
            command.arg("--start-gate").arg(&self.gate);
        }
        // Neither a real broker nor inherited worker identity may be needed.
        command
            .env_remove("HARNX_NATS_URL")
            .env_remove("HARNX_NATS_TOKEN")
            .env_remove("HARNX_NATS_SERVER")
            .env_remove("HARNX_SERVER_SCOPE")
            .env("HARNX_LOG_LEVEL", "info")
            .env("HARNX_LOG_FORMAT", "text")
            .env("HARNX_LOG_FILTER", "harnx")
            .env("HARNX_STATE_DIR", self.dir.path())
            .kill_on_drop(true)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        command
    }

    pub(crate) async fn rejected_before_spawn(
        &self,
        flags: &[&str],
        diagnostic: &str,
    ) -> Result<()> {
        let output = tokio::time::timeout(DEADLINE, self.command(flags, false).output()).await??;
        assert!(!output.status.success(), "{output:?}");
        assert!(output.stdout.is_empty(), "unexpected stdout: {output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(diagnostic),
            "{output:?}"
        );
        assert!(
            !self.spawn_log.exists(),
            "invalid command spawned the wrapped child"
        );
        assert!(
            !self.lifetime_lock.exists(),
            "child started before validation"
        );
        Ok(())
    }

    pub(crate) async fn run(&self, flags: &[&str]) -> Result<Output> {
        let mut child = self.command(flags, true).spawn()?;
        let bridge_pid = child.id().context("bridge PID")?;
        let pid = tokio::time::timeout(DEADLINE, async {
            let pid = loop {
                if let Ok(text) = std::fs::read_to_string(&self.spawn_log) {
                    if let Ok(pid) = text.trim().parse::<u32>() {
                        break pid;
                    }
                }
                assert!(
                    child.try_wait()?.is_none(),
                    "bridge exited before mock recorded PID"
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            };
            Ok::<_, anyhow::Error>(pid)
        })
        .await??;
        assert_ne!(
            pid, bridge_pid,
            "recorded bridge rather than wrapped child PID"
        );
        assert!(pid > 0);
        let lock = open_lock(&self.lifetime_lock)?;
        assert!(
            matches!(lock.try_lock(), Err(TryLockError::WouldBlock)),
            "child {pid} did not hold its lifetime lock"
        );
        std::fs::write(&self.gate, "start")?;
        let output = tokio::time::timeout(DEADLINE, child.wait_with_output()).await??;
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(&format!("child pid {pid}")),
            "spawn audit did not identify bridge's actual wrapped PID {pid}: {stderr}"
        );
        // This mock ignores Unix parent-death SIGTERM and stays alive after stdio
        // closure. Only termination releases this lock; EOF alone cannot pass.
        lock.try_lock()
            .with_context(|| format!("wrapped child {pid} survived bridge exit"))?;
        lock.unlock()?;
        Ok(output)
    }

    pub(crate) fn requests(&self) -> Result<Vec<Value>> {
        std::fs::read_to_string(&self.request_log)?
            .lines()
            .map(|line| serde_json::from_str(line).map_err(Into::into))
            .collect()
    }

    fn assert_initialized_call(&self, args: &Value) -> Result<()> {
        let events = self.requests()?;
        let mut methods: Vec<_> = events
            .iter()
            .map(|event| event["method"].as_str().unwrap())
            .collect();
        assert_eq!(events[0]["method"], "initialize");
        methods.sort_unstable();
        assert_eq!(
            methods,
            [
                "initialize",
                "notifications/initialized",
                "tools/call",
                "tools/list"
            ]
        );
        let listed = events
            .iter()
            .position(|event| event["method"] == "tools/list")
            .unwrap();
        let called = events
            .iter()
            .position(|event| event["method"] == "tools/call")
            .unwrap();
        assert!(listed < called, "call happened before tools/list");
        assert!(events[0]["params"]["protocolVersion"].as_str().is_some());
        assert_eq!(events[called]["params"]["name"], "mixed_tool");
        assert_eq!(&events[called]["params"]["arguments"], args);
        Ok(())
    }
}

fn open_lock(path: &Path) -> Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(Into::into)
}

fn assert_json_result(output: &Output, expected: &Value, success: bool) -> Result<()> {
    assert_eq!(
        output.status.success(),
        success,
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: Value =
        serde_json::from_slice(&output.stdout).context("stdout is one complete JSON result")?;
    assert_eq!(
        &value, expected,
        "full MCP content/schema/metadata fidelity"
    );
    Ok(())
}

#[tokio::test]
async fn mixed_structured_meta_success_preserved_without_nats_and_child_reaped() -> Result<()> {
    let expected = mixed_result(false);
    let fixture = Fixture::new(json!({"call_result":expected}))?;
    let args = json!({"text":"spaces and \"quotes\"","nested":{"items":[1,2]},"optional":null});
    let raw = args.to_string();
    let output = fixture
        .run(&["--call-tool", "mixed_tool", "--tool-args", &raw])
        .await?;
    assert_json_result(&output, &expected, true)?;
    assert!(!String::from_utf8_lossy(&output.stderr).contains("error:"));
    fixture.assert_initialized_call(&args)?;
    Ok(())
}

#[tokio::test]
async fn mixed_structured_meta_tool_error_is_json_nonzero_with_diagnostic_and_child_reaped(
) -> Result<()> {
    let expected = mixed_result(true);
    let fixture = Fixture::new(json!({"call_result":expected}))?;
    let output = fixture
        .run(&[
            "--name",
            "explicit",
            "--call-tool",
            "mixed_tool",
            "--tool-args",
            "{}",
        ])
        .await?;
    assert_json_result(&output, &expected, false)?;
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("reported isError: true"));
    fixture.assert_initialized_call(&json!({}))?;
    Ok(())
}

#[tokio::test]
async fn omitted_tool_arguments_default_to_object() -> Result<()> {
    let expected = mixed_result(false);
    let fixture = Fixture::new(json!({"call_result":expected}))?;
    let output = fixture.run(&["--call-tool", "mixed_tool"]).await?;
    assert_json_result(&output, &expected, true)?;
    fixture.assert_initialized_call(&json!({}))?;
    Ok(())
}

#[tokio::test]
async fn initialized_tools_call_json_rpc_error_is_not_tool_result_or_startup_failure() -> Result<()>
{
    let fixture = Fixture::new(
        json!({"call_error":{"code":-32602,"message":"invocation protocol sentinel","data":{"reason":"deterministic invalid params"}}}),
    )?;
    let output = fixture.run(&["--call-tool", "mixed_tool"]).await?;
    fixture.assert_initialized_call(&json!({}))?;
    assert_eq!(output.status.code(), Some(1));
    assert!(
        output.stdout.is_empty(),
        "protocol error fabricated a CallToolResult"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("tool invocation failed"), "{stderr}");
    assert!(
        stderr.contains("-32602") && stderr.contains("invocation protocol sentinel"),
        "{stderr}"
    );
    assert!(
        !stderr.contains("failed to connect to MCP child server"),
        "{stderr}"
    );
    Ok(())
}

#[tokio::test]
async fn initialized_transport_disconnect_has_distinct_failure_and_child_reaped() -> Result<()> {
    let fixture = Fixture::new(json!({"disconnect_on_call":true}))?;
    let output = fixture.run(&["--call-tool", "mixed_tool"]).await?;
    fixture.assert_initialized_call(&json!({}))?;
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("tool invocation failed"), "{stderr}");
    assert!(!stderr.contains("invocation protocol sentinel"));
    Ok(())
}

#[tokio::test]
async fn startup_protocol_error_reaps_lingering_child_without_invoking() -> Result<()> {
    let fixture =
        Fixture::new(json!({"initialize_error":{"code":-32602,"message":"initialize sentinel"}}))?;
    let output = fixture.run(&["--call-tool", "mixed_tool"]).await?;
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("failed to connect to MCP child server")
    );
    let events = fixture.requests()?;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["method"], "initialize");
    Ok(())
}

#[tokio::test]
async fn unknown_tool_after_discovery_fails_without_call_and_reaps_child() -> Result<()> {
    let fixture = Fixture::new(json!({}))?;
    let output = fixture.run(&["--call-tool", "unknown_tool"]).await?;
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("tool 'unknown_tool' not found"));
    // Assert initialize came first (causality requirement), but allow notifications/list
    // in any order since they're dispatched concurrently from stdio callbacks.
    // The critical invariants: initialize first, no tools/call (tool not found).
    let events = fixture.requests()?;
    let mut methods: Vec<_> = events
        .iter()
        .map(|event| event["method"].as_str().unwrap())
        .collect();
    assert_eq!(
        methods.first(),
        Some(&"initialize"),
        "initialize must be first"
    );
    methods.sort_unstable();
    assert_eq!(
        methods,
        ["initialize", "notifications/initialized", "tools/list"],
        "no tools/call should be present (unknown tool)"
    );
    // Verify no tools/call was attempted (key evidence of early failure)
    assert!(
        !events.iter().any(|e| e["method"] == "tools/call"),
        "must not attempt tool call for unknown tool"
    );
    Ok(())
}

#[tokio::test]
async fn malformed_and_nonobject_json_are_rejected_before_spawn() -> Result<()> {
    for (raw, diagnostic) in [
        ("{bad", "invalid JSON in --tool-args"),
        ("", "invalid JSON in --tool-args"),
        ("null", "must be a JSON object"),
        ("[]", "must be a JSON object"),
        ("1", "must be a JSON object"),
        ("true", "must be a JSON object"),
        ("\"text\"", "must be a JSON object"),
    ] {
        Fixture::new(json!({}))?
            .rejected_before_spawn(
                &["--call-tool", "mixed_tool", "--tool-args", raw],
                diagnostic,
            )
            .await?;
    }
    Ok(())
}

#[tokio::test]
async fn incompatible_modes_and_arguments_require_call_even_for_default_object() -> Result<()> {
    for flags in [
        vec!["--tool-args", "{}"],
        vec!["--tool-args={}"],
        vec!["--tool-args", ""],
        vec!["--list-tools", "--tool-args", "{}"],
        vec!["--name", "named", "--tool-args", "{}"],
        vec!["--list-tools", "--call-tool", "mixed_tool"],
    ] {
        Fixture::new(json!({}))?
            .rejected_before_spawn(&flags, "--call-tool")
            .await?;
    }
    Ok(())
}

#[tokio::test]
async fn enable_tool_filters_apply_to_direct_calls_before_child_spawn() -> Result<()> {
    Fixture::new(json!({}))?
        .rejected_before_spawn(
            &["--call-tool", "mixed_tool", "--enable-tool", "other*"],
            "excluded by --enable-tool",
        )
        .await?;
    Fixture::new(json!({}))?
        .rejected_before_spawn(&["--call-tool", "mixed_tool", "--enable-tool", "["], "glob")
        .await?;
    let expected = mixed_result(false);
    let fixture = Fixture::new(json!({"call_result":expected}))?;
    let output = fixture
        .run(&["--call-tool", "mixed_tool", "--enable-tool", "mixed_*"])
        .await?;
    assert_json_result(&output, &expected, true)?;
    Ok(())
}

#[tokio::test]
async fn existing_list_mode_keeps_human_output_filters_and_child_cleanup() -> Result<()> {
    let fixture = Fixture::new(json!({}))?;
    let output = fixture.run(&["--list-tools", "--name", "fixture"]).await?;
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout)?;
    assert!(
        stdout.starts_with("MCP server 'fixture': 1 tool(s)\n"),
        "{stdout}"
    );
    assert!(stdout.contains("mixed_tool"));
    let fixture = Fixture::new(json!({}))?;
    let filtered = fixture
        .run(&["--list-tools", "--enable-tool", "other*"])
        .await?;
    assert!(filtered.status.success());
    assert_eq!(
        String::from_utf8(filtered.stdout)?,
        "MCP server 'mcp-diagnostic': 0 tool(s)\n\n  (the server completed its handshake but advertises no tools)\n"
    );
    assert_eq!(fixture.requests()?.len(), 3);
    Ok(())
}

fn listed_tool_names(output: &Output) -> Result<(String, Vec<String>)> {
    assert!(output.status.success(), "{output:?}");
    let listing: harnx_toolset::listing::ToolListing = serde_json::from_slice(&output.stdout)?;
    Ok((
        listing.server,
        listing.tools.into_iter().map(|tool| tool.name).collect(),
    ))
}

#[tokio::test]
async fn list_tools_json_matches_tool_listing() -> Result<()> {
    let fixture = Fixture::new(json!({}))?;
    let output = fixture
        .run(&["--list-tools", "--format", "json", "--name", "fixture"])
        .await?;
    let (server, names) = listed_tool_names(&output)?;
    assert_eq!(server, "fixture");
    assert_eq!(names, ["mixed_tool"]);
    Ok(())
}

#[tokio::test]
async fn list_tools_json_honours_enable_tool() -> Result<()> {
    let fixture = Fixture::new(json!({}))?;
    let output = fixture
        .run(&["--list-tools", "--format=json", "--enable-tool", "other*"])
        .await?;
    let (server, names) = listed_tool_names(&output)?;
    assert_eq!(server, "mcp-diagnostic");
    assert!(names.is_empty(), "{names:?}");
    Ok(())
}

/// Output policies shape results only: the advertised tool schemas are the
/// same with or without policy flags (no injected arguments).
#[tokio::test]
async fn output_policy_flags_leave_tool_schemas_unchanged() -> Result<()> {
    let schema =
        json!({"type": "object", "properties": {"q": {"type": "string"}}, "required": ["q"]});
    let tools = json!([{"name": "mixed_tool", "description": "schema", "input_schema": schema}]);
    let plain = Fixture::new(json!({"tools": tools}))?
        .run(&["--list-tools", "--format", "json"])
        .await?;
    let with_policy = Fixture::new(json!({"tools": tools}))?
        .run(&[
            "--list-tools",
            "--format",
            "json",
            "--max-result-bytes",
            "2048",
            "--result-shape",
            "json",
            "--no-result-outline",
            "--tool-result-policy",
            "mixed_*=shape:ndjson,retain:false",
        ])
        .await?;
    assert!(with_policy.status.success(), "{with_policy:?}");
    let plain: Value = serde_json::from_slice(&plain.stdout)?;
    let with_policy: Value = serde_json::from_slice(&with_policy.stdout)?;
    assert_eq!(plain, with_policy);
    let listed = &with_policy["tools"][0];
    assert_eq!(listed["input_schema"], schema, "{listed}");
    Ok(())
}

#[tokio::test]
async fn format_requires_list_tools() -> Result<()> {
    Fixture::new(json!({}))?
        .rejected_before_spawn(&["--format", "json"], "--list-tools")
        .await
}

#[tokio::test]
async fn default_result_limit_preserves_results_above_old_cap() -> Result<()> {
    let expected = json!({"content": [{"type": "text", "text": "x".repeat(100_000)}]});
    let fixture = Fixture::new(json!({"call_result": expected}))?;
    let output = fixture.run(&["--call-tool", "mixed_tool"]).await?;
    assert_json_result(&output, &expected, true)?;
    Ok(())
}

/// Without a session there is nowhere to retain the original, so an oversized
/// success is replaced by a bounded summary. It is still the tool's success,
/// so `--call-tool` exits zero.
#[tokio::test]
async fn oversized_contextless_success_is_bounded_summary_and_exits_zero() -> Result<()> {
    let fixture = Fixture::new(
        json!({"call_result": {"content": [{"type": "text", "text": "large".repeat(30000)}]}}),
    )?;
    let output = fixture.run(&["--call-tool", "mixed_tool"]).await?;
    assert!(output.status.success(), "{output:?}");
    let result: Value = serde_json::from_slice(&output.stdout)?;
    assert!(
        serde_json::to_vec(&result)?.len()
            <= harnx_mcp_bridge::result_limits::DEFAULT_MAX_RESULT_BYTES
    );
    assert_ne!(result["isError"], true, "{result}");
    let message = result["content"][0]["text"].as_str().unwrap();
    assert!(
        message.contains("exceeded the 131072-byte result limit"),
        "{message}"
    );
    assert!(message.contains("original not retained"), "{message}");
    assert!(!message.contains("cid:"), "{message}");
    Ok(())
}

/// An oversized result the upstream marked `isError` stays an error after
/// bounding, so `--call-tool` still exits nonzero.
#[tokio::test]
async fn oversized_upstream_error_stays_error_and_exits_nonzero() -> Result<()> {
    let fixture = Fixture::new(json!({"call_result": {
        "content": [{"type": "text", "text": "large".repeat(30000)}],
        "isError": true
    }}))?;
    let output = fixture.run(&["--call-tool", "mixed_tool"]).await?;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let result: Value = serde_json::from_slice(&output.stdout)?;
    assert!(
        serde_json::to_vec(&result)?.len()
            <= harnx_mcp_bridge::result_limits::DEFAULT_MAX_RESULT_BYTES
    );
    assert_eq!(result["isError"], true, "{result}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("reported isError: true"));
    Ok(())
}

#[tokio::test]
async fn result_limit_env_cli_precedence_and_validation() -> Result<()> {
    let expected = json!({"content": [{"type": "text", "text": "x".repeat(2000)}]});
    let fixture = Fixture::new(json!({"call_result": expected}))?;
    // The environment limit applies: the 2 KB result is bounded to 1 KiB.
    let output = fixture
        .command(&["--call-tool", "mixed_tool"], false)
        .env("HARNX_MCP_MAX_RESULT_BYTES", "1024")
        .output()
        .await?;
    assert!(output.status.success(), "{output:?}");
    let result: Value = serde_json::from_slice(&output.stdout)?;
    assert!(serde_json::to_vec(&result)?.len() <= 1024);
    assert_ne!(result, expected);
    assert!(
        result["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("exceeded the 1024-byte result limit"),
        "{result}"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("effective for 'mixed_tool': max_bytes=1024"),
        "{stderr}"
    );
    // The command line wins over the environment.
    let output = fixture
        .command(
            &["--max-result-bytes", "4096", "--call-tool", "mixed_tool"],
            false,
        )
        .env("HARNX_MCP_MAX_RESULT_BYTES", "1024")
        .output()
        .await?;
    assert!(output.status.success(), "{output:?}");
    assert_eq!(serde_json::from_slice::<Value>(&output.stdout)?, expected);
    for invalid in ["0", "1023", "invalid"] {
        let fixture = Fixture::new(json!({}))?;
        let output = fixture
            .command(&["--call-tool", "mixed_tool"], false)
            .env("HARNX_MCP_MAX_RESULT_BYTES", invalid)
            .output()
            .await?;
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(!fixture.spawn_log.exists());
    }
    Fixture::new(json!({}))?
        .rejected_before_spawn(
            &["--max-result-bytes", "1", "--call-tool", "mixed_tool"],
            "must be at least 1024",
        )
        .await?;
    // A valid CLI value also overrides an invalid inherited environment value.
    let output = fixture
        .command(
            &["--max-result-bytes", "4096", "--call-tool", "mixed_tool"],
            false,
        )
        .env("HARNX_MCP_MAX_RESULT_BYTES", "invalid")
        .output()
        .await?;
    assert!(output.status.success(), "{output:?}");
    Ok(())
}

/// `--tool-result-policy` overrides are matched against the exposed tool name
/// in order; the first match wins even when a later one also matches.
#[tokio::test]
async fn first_matching_tool_result_policy_wins() -> Result<()> {
    let expected = json!({"content": [{"type": "text", "text": "x".repeat(2000)}]});
    let fixture = Fixture::new(json!({"call_result": expected}))?;
    let output = fixture
        .command(
            &[
                "--max-result-bytes",
                "1024",
                "--tool-result-policy",
                "mixed_*=max_bytes:8192",
                "--tool-result-policy",
                "mixed_tool=max_bytes:1024",
                "--call-tool",
                "mixed_tool",
            ],
            false,
        )
        .output()
        .await?;
    assert!(output.status.success(), "{output:?}");
    assert_eq!(serde_json::from_slice::<Value>(&output.stdout)?, expected);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("effective for 'mixed_tool': max_bytes=8192"),
        "{stderr}"
    );
    // An override for another tool leaves the default in force.
    let output = fixture
        .command(
            &[
                "--max-result-bytes",
                "1024",
                "--tool-result-policy",
                "other=max_bytes:8192",
                "--call-tool",
                "mixed_tool",
            ],
            false,
        )
        .output()
        .await?;
    assert!(output.status.success(), "{output:?}");
    let result: Value = serde_json::from_slice(&output.stdout)?;
    assert!(serde_json::to_vec(&result)?.len() <= 1024, "{result}");
    Ok(())
}

/// A server that speaks the 2026-07-28 revision negotiates it through
/// `server/discover`: there is no legacy `initialize` handshake at all, and
/// tools/call works unchanged. This is the MRTR-capable path Part B of T4.3
/// depends on for `input_required` round trips.
#[tokio::test]
async fn modern_server_negotiates_discover_flow_without_initialize() -> Result<()> {
    let expected = mixed_result(false);
    let fixture = Fixture::new(json!({"call_result": expected, "legacy": false}))?;
    let output = fixture
        .run(&["--call-tool", "mixed_tool", "--tool-args", "{}"])
        .await?;
    assert_json_result(&output, &expected, true)?;
    let events = fixture.requests()?;
    let methods: Vec<&str> = events
        .iter()
        .map(|event| event["method"].as_str().unwrap())
        .collect();
    assert!(
        !methods.contains(&"initialize"),
        "modern flow sends no legacy handshake: {methods:?}"
    );
    assert!(
        !methods.contains(&"notifications/initialized"),
        "{methods:?}"
    );
    assert!(methods.contains(&"tools/list"));
    assert!(methods.contains(&"tools/call"));
    Ok(())
}
