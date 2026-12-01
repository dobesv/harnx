//! What a script tool's result looks like to the `bash` tool: the fields
//! `help` lists, the declared mapping its command follows, the value Python
//! gets, and the `output: mcp` envelope split between model and scripts.

use super::*;

/// A script tool with no inner tools whose Bash body prints `stdout`.
fn printing_tool(name: &str, output: &str, stdout: &str) -> Value {
    let mut tool = script_tool(name, &format!("echo '{stdout}'"), json!([]));
    tool["output"] = json!(output);
    tool
}

async fn run_bash(fixture: &Fixture, script: &str) -> String {
    let output = eval_one(&fixture.ctx, "bash", json!({"script": script})).await;
    assert_eq!(output["status"], "ok", "{output}");
    extract_bash_stdout(&output)
}

/// `help` lists the declared fields; the command prints the mapped field
/// and exits with the mapped status, and `-o json` prints the whole value.
#[tokio::test(flavor = "multi_thread")]
async fn bash_commands_follow_a_script_tools_declared_result() -> Result<()> {
    let mut tool = script_tool(
        "issue_lines",
        r#"n=$(tool_input | jq .number)
echo "{\"lines\": [\"a\", \"b\"], \"status\": $n}""#,
        json!([]),
    );
    tool["output"] = json!("json");
    tool["output_schema"] = json!({
        "type": "object",
        "properties": {
            "lines": {"type": "array", "items": {"type": "string"}, "description": "One issue per line."},
            "status": {"type": "integer"}
        }
    });
    tool["script_output"] = json!({"stdout": "lines", "exit_code": "status"});
    let config = test_config(
        &[tool],
        "---\nuse_tools: [bash]\nbash_tools: [issue_lines]\n---\n",
        Vec::new(),
    );
    let fixture = fixture(config, Arc::new(Probe::default())).await;

    let help = run_bash(&fixture, "help issue_lines").await;
    assert!(help.contains("FIELDS (-o json)"), "{help}");
    assert!(help.contains("One issue per line."), "{help}");

    let stdout = run_bash(
        &fixture,
        "set +e\nissue_lines --number 0\nissue_lines --number 3\necho \"exit=$?\"\nissue_lines --number 0 -o json",
    )
    .await;
    assert_eq!(
        stdout,
        "a\nb\na\nb\nexit=3\n{\"lines\":[\"a\",\"b\"],\"status\":0}\n"
    );
    Ok(())
}

/// Python in the `bash` tool gets an `output: json` array or number as
/// that value, and an object that has a `content` key as the object.
#[tokio::test(flavor = "multi_thread")]
async fn bash_python_gets_json_results_as_values() -> Result<()> {
    let config = test_config(
        &[
            printing_tool("pair", "json", "[1, 2]"),
            printing_tool("answer", "json", "42"),
            printing_tool("record", "json", r#"{"content": [1], "title": "x"}"#),
        ],
        "---\nuse_tools: [bash]\nbash_tools: [pair, answer, record]\n---\n",
        Vec::new(),
    );
    let fixture = fixture(config, Arc::new(Probe::default())).await;

    let stdout = run_bash(
        &fixture,
        r#"python3 - <<'PY'
print(tools.pair(number=1)[1] + tools.answer(number=1))
print(tools.record(number=1)["title"])
PY
record --number 1"#,
    )
    .await;
    assert_eq!(stdout, "44\nx\n{\"content\":[1],\"title\":\"x\"}\n");
    Ok(())
}

/// `output: mcp`: the model gets the envelope's `content` only, and a
/// `bash` command reads its `structuredContent`.
#[tokio::test(flavor = "multi_thread")]
async fn mcp_output_splits_model_text_from_script_fields() -> Result<()> {
    let envelope = r#"{"content": [{"type": "text", "text": "2 open issues"}], "structuredContent": {"count": 2}}"#;
    let config = test_config(
        &[printing_tool("issue_count", "mcp", envelope)],
        "---\nuse_tools: [bash, issue_count]\nbash_tools: [issue_count]\n---\n",
        Vec::new(),
    );
    let fixture = fixture(config, Arc::new(Probe::default())).await;

    let direct = eval_one(&fixture.ctx, "issue_count", json!({"number": 1})).await;
    assert_eq!(
        direct,
        json!({"content": [{"type": "text", "text": "2 open issues"}]})
    );

    let stdout = run_bash(
        &fixture,
        "issue_count --number 1\nissue_count --number 1 -o text",
    )
    .await;
    assert_eq!(stdout, "{\"count\":2}\n2 open issues\n");
    Ok(())
}
