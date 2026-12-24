//! Calls from a model script that need a person: the script can't ask, so the
//! model has to learn what is missing and whether a direct call would help.

use super::fixture::{bash, config, Fixture};
use harnx_core::{abort::create_abort_signal, tool::ToolCall};
use harnx_runtime::config::{agent::Agent, AgentConfig};
use serde_json::{json, Value};

const SURFACE: &str = r#"{"version":"1.0","createSurface":{"components":[{"id":"root","component":"Card","child":"body"},{"id":"body","component":"Column","children":["prompt","submit_label","submit"]},{"id":"prompt","component":"Text","text":"Which one?"},{"id":"submit_label","component":"Text","text":"Submit"},{"id":"submit","component":"Button","child":"submit_label","action":{"event":{"name":"submit"}}}]}}"#;

fn confirm_entry() -> Value {
    bash("confirm 'Proceed?'; next")
}

fn interact_entry() -> Value {
    bash(&format!("interact '{SURFACE}'\nnext"))
}

/// The agent's scripts can call the probe tools, but the model can't.
async fn script_only_fixture(entry: Value) -> Fixture {
    let config = config(vec![entry]);
    let mut agent = AgentConfig::from_prompt("Script-only tools");
    agent.set_use_tools(Some(vec!["bash".into()]));
    agent.set_bash_tools(Some(vec!["probe_*".into()]));
    config.write().agent = Some(Agent::new(agent));
    Fixture::with_config(config).await
}

/// The `bash` tool's result for `script`, as the model gets it.
async fn run_script(fixture: &Fixture, script: &str) -> Value {
    let call = ToolCall::new(
        "bash".into(),
        json!({ "script": script }),
        Some("bash-root".into()),
        None,
    );
    harnx_engine::tool::eval_tool_calls(&fixture.ctx, vec![call], &create_abort_signal())
        .await
        .unwrap()
        .remove(0)
        .output
}

/// Runs one probe call from Bash and from Python, and checks what each
/// language reports. `needs` is what is missing; `hint` is the advice, which
/// each language phrases for itself.
async fn assert_reported(fixture: &Fixture, arguments: Value, needs: &str, hint: [&str; 2]) {
    let [bash_hint, python_hint] = hint;
    let script = format!("probe_run --json '{arguments}'; echo unreachable");
    let output = run_script(fixture, &script).await.to_string();
    assert!(output.contains("\"exit_code\":126"), "{output}");
    let expected = format!("needs {needs}: probe_run; {bash_hint}");
    assert!(output.contains(&expected), "{output}");
    assert!(!output.contains("blocked: "), "{output}");

    let script = format!(
        "python3 - <<'EOF'\nimport json\ntry:\n    \
         tools.probe_run(**json.loads('{arguments}'))\n\
         except RuntimeError as e:\n    print('caught', e)\nEOF"
    );
    let output = run_script(fixture, &script).await.to_string();
    let expected = format!("caught probe_run: needs {needs}; {python_hint}");
    assert!(output.contains(&expected), "{output}");
}

const DIRECT: [&str; 2] = [
    "call it directly instead of from bash",
    "call probe_run directly, outside the script",
];
const SCRIPT_ONLY: [&str; 2] = [
    "a script can't ask for it, and probe_run isn't one of your direct tools",
    "a script can't ask for it, and probe_run isn't one of your direct tools",
];

#[tokio::test(flavor = "multi_thread")]
async fn a_script_call_behind_confirm_says_it_needs_approval() {
    let fixture = Fixture::new(vec![confirm_entry()]).await;
    assert_reported(&fixture, json!({}), "approval", DIRECT).await;
    assert!(fixture.calls().is_empty(), "the gated tool must not run");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_script_call_behind_a_form_says_it_needs_user_input() {
    let fixture = Fixture::new(vec![interact_entry()]).await;
    assert_reported(&fixture, json!({}), "user input", DIRECT).await;
    assert!(fixture.calls().is_empty(), "the gated tool must not run");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tool_that_asks_for_itself_in_a_script_says_what_it_needs() {
    // With and without a middleware chain around the tool.
    for entries in [vec![], vec![bash("next")]] {
        let fixture = Fixture::new(entries).await;
        assert_reported(&fixture, json!({"ask": "confirm"}), "approval", DIRECT).await;
        assert_reported(&fixture, json!({"ask": "url"}), "user input", DIRECT).await;
        assert_eq!(fixture.calls().len(), 4, "two calls from each language");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_script_only_tool_is_not_recommended_for_a_direct_call() {
    let fixture = script_only_fixture(confirm_entry()).await;
    assert_reported(&fixture, json!({}), "approval", SCRIPT_ONLY).await;
    assert!(fixture.calls().is_empty(), "the gated tool must not run");
}
