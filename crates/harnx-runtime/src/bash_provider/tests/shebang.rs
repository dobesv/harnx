//! A shebang on the `bash` tool's script picks the interpreter (#3197).

use super::*;

const PYTHON_SHEBANGS: [&str; 4] = [
    "#!/usr/bin/env python3",
    "#!/usr/bin/python3",
    "#!/usr/bin/env python",
    "#!/usr/bin/env -S python3 -u",
];

/// A stand-in for the tool the issue's failing script called.
struct NoteTool;

#[async_trait::async_trait]
impl ToolProvider for NoteTool {
    fn name(&self) -> &str {
        "notes"
    }

    fn has_tool(&self, tool_name: &str) -> bool {
        tool_name == "plans_get_note"
    }

    async fn call_tool(
        &self,
        _name: &str,
        args: Value,
        _abort: &AbortSignal,
    ) -> Result<ToolProviderOutput, ToolError> {
        Ok(ToolProviderOutput::new(json!({
            "content": [{"type": "text", "text": "note"}],
            "structuredContent": {"id": args["note_id"], "body": "remember"},
        })))
    }
}

fn note_harness() -> Harness {
    let mut declaration = inner_declarations().remove(0);
    declaration.name = "plans_get_note".into();
    declaration.parameters = serde_json::from_value(json!({
        "properties": {"plan": {"type": "string"}, "note_id": {"type": "string"}},
        "required": ["plan", "note_id"],
    }))
    .unwrap();
    build_harness_with(
        Arc::new(NoteTool),
        Vec::new(),
        None,
        true,
        (vec![declaration], Default::default()),
    )
}

/// A provider with no tools, so Python runs without the `tools` prelude.
fn toolless_harness() -> Harness {
    build_harness_with(
        FakeProvider::new(),
        Vec::new(),
        None,
        true,
        (Vec::new(), Default::default()),
    )
}

fn failed_stderr(result: Result<ToolProviderOutput, ToolError>) -> String {
    let error = recoverable(result, "a failed script");
    let partial = partial_result_of(&error).expect("a failed run carries its output");
    partial["stderr"].as_str().unwrap().to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_python_shebang_runs_the_script_as_python() {
    let (bash, _slot, _ctx) = harness(FakeProvider::new(), vec![]);
    let (toolless, _toolless_slot, _toolless_ctx) = toolless_harness();
    for provider in [&bash, &toolless] {
        for shebang in PYTHON_SHEBANGS {
            let script = format!("{shebang}\nimport json\nprint(json.dumps({{\"a\": 1}}))\n");
            let output = ok(run(provider, &script, &create_abort_signal()).await);
            assert_eq!(
                output.value["stdout"], "{\"a\": 1}\n",
                "{shebang}: {}",
                output.value
            );
            assert_eq!(output.value["exit_code"], 0, "{shebang}: {}", output.value);
            assert_eq!(output.value["status"], "ok", "{shebang}: {}", output.value);
        }
    }
}

/// The script from #3197, which failed with exit 127 before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_issues_script_calls_a_tool_under_a_python_shebang() {
    let (bash, _slot, _ctx) = note_harness();
    let script = "#!/usr/bin/env python3\n\
                  import json\n\
                  note = tools.plans_get_note(plan='cid:plan:x', note_id='decisions')\n\
                  print(json.dumps(note['body']), note['id'])\n";
    let output = ok(run(&bash, script, &create_abort_signal()).await);
    assert_eq!(
        output.value["stdout"], "\"remember\" decisions\n",
        "{}",
        output.value
    );
    let trace = output.value["trace"].as_array().unwrap();
    assert_eq!(trace.len(), 1, "{}", output.value);
    assert_eq!(trace[0]["name"], "plans_get_note");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn env_values_reach_python_under_a_shebang() {
    let (bash, _slot, _ctx) = harness(FakeProvider::new(), vec![]);
    let output = ok(bash
        .call_tool(
            BASH_TOOL_NAME,
            json!({
                "script": "#!/usr/bin/env python3\nimport os\nprint(os.getenv('NOTE'))",
                "env": [{"name": "NOTE", "value": "it's \"quoted\" $HOME"}],
            }),
            &create_abort_signal(),
        )
        .await);
    assert_eq!(
        output.value["stdout"], "it's \"quoted\" $HOME\n",
        "{}",
        output.value
    );
}

/// Line 1 is the shebang, so the `raise` on line 4 must report line 4, with
/// and without the `tools` prelude.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn python_traceback_lines_count_the_shebang_line() {
    let script = "#!/usr/bin/env python3\nx = 1\n\nraise ValueError('boom')\n";
    let (bash, _slot, _ctx) = harness(FakeProvider::new(), vec![]);
    let (toolless, _toolless_slot, _toolless_ctx) = toolless_harness();
    for (what, provider) in [("with tools", &bash), ("without tools", &toolless)] {
        let stderr = failed_stderr(run(provider, script, &create_abort_signal()).await);
        assert!(
            stderr.contains("  File \"<stdin>\", line 4, in <module>\n"),
            "{what}: {stderr}"
        );
        assert!(stderr.contains("ValueError: boom"), "{what}: {stderr}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shell_shebangs_still_run_as_bash() {
    let inner = FakeProvider::new();
    let (bash, _slot, _ctx) = harness(inner.clone(), vec![]);
    for shebang in ["#!/bin/bash -e", "#!/usr/bin/env bash", "#!/bin/sh", "#!"] {
        let script = format!("{shebang}\nfs_read --path a\necho \"$((1 + 1))\"");
        let output = ok(run(&bash, &script, &create_abort_signal()).await);
        assert_eq!(
            output.value["stdout"], "fs_read:a\n2\n",
            "{shebang}: {}",
            output.value
        );
    }
    assert_eq!(inner.calls.lock().unwrap().len(), 4);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unsupported_interpreter_is_refused_before_anything_runs() {
    let inner = FakeProvider::new();
    let (bash, _slot, _ctx) = harness(inner.clone(), vec![]);
    let error = recoverable(
        run(
            &bash,
            "#!/usr/bin/env node\nfs_read --path a\necho ran",
            &create_abort_signal(),
        )
        .await,
        "an unsupported interpreter",
    );
    let message = format!("{error:#}");
    assert!(message.contains("\"node\""), "{message}");
    for supported in ["bash", "sh", "python3", "python"] {
        assert!(message.contains(supported), "{message}");
    }
    assert!(partial_result_of(&error).is_none(), "{message}");
    assert!(inner.calls.lock().unwrap().is_empty());
}
