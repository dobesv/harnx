use super::*;

const PROMPT: &str = "Check the \"retry\" path and `Config::init`.\nDon't expand $HOME or ${x}.";

async fn call(bash: &BashProvider, arguments: Value) -> Result<ToolProviderOutput, ToolError> {
    bash.call_tool(BASH_TOOL_NAME, arguments, &create_abort_signal())
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn env_values_reach_the_script_and_inner_tool_arguments_unchanged() {
    let fake = FakeProvider::new();
    let (bash, _slot, _ctx) = harness(fake.clone(), Vec::new());
    let output = ok(call(
        &bash,
        json!({
            "script": "printf '%s' \"$PROMPT\"; fs_read --path \"$PROMPT\" > /dev/null",
            "env": [{"name": "PROMPT", "value": PROMPT}],
        }),
    )
    .await);
    assert_eq!(output.value["stdout"], PROMPT, "{}", output.value);
    let calls = fake.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].1["path"], PROMPT);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn null_env_runs_like_no_env() {
    let (bash, _slot, _ctx) = harness(FakeProvider::new(), Vec::new());
    let output = ok(call(&bash, json!({"script": "echo ok", "env": null})).await);
    assert_eq!(output.value["stdout"], "ok\n");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn invalid_env_is_recoverable_and_runs_nothing() {
    for (env, expected) in [
        (json!([{"name": "IFS", "value": ","}]), "reserved"),
        (
            json!([{"name": "BASHKIT_ALLOW_INPROCESS_SQLITE", "value": "1"}]),
            "reserved",
        ),
        (
            json!([{"name": "1X", "value": ""}]),
            "not a shell variable name",
        ),
        (
            json!([{"name": "A", "value": "1"}, {"name": "A", "value": "2"}]),
            "more than once",
        ),
        (json!([{"name": "A"}]), "invalid bash arguments"),
        (json!({"A": "1"}), "invalid bash arguments"),
    ] {
        let fake = FakeProvider::new();
        let (bash, _slot, _ctx) = harness(fake.clone(), Vec::new());
        let error = recoverable(
            call(&bash, json!({"script": "fs_read --path a", "env": env})).await,
            "invalid env",
        );
        assert!(format!("{error:#}").contains(expected), "{env}: {error:#}");
        assert!(
            fake.calls.lock().unwrap().is_empty(),
            "{env} ran the script"
        );
    }
}
