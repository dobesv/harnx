use super::{
    call_tool, execution_id, fixture, invoke_tool, is_error, json, make_log, result_text,
    BashToolset, ToolInvokeError,
};

#[tokio::test]
async fn script_exec_strict_rejects_invalid_utf8_and_retains_outcome() {
    let (dir, server) = fixture();
    let toolset = BashToolset::from_server(server);
    let command = "printf 'prefix\\377suffix\\n'; exit 7";

    let control_args = json!({ "command": command, "working_dir": dir.path() });
    let control = call_tool(&toolset, "exec", control_args, true).await;
    assert!(!is_error(&control), "{control}");
    assert_eq!(control["structuredContent"]["exit_code"], json!(7));
    assert_eq!(
        control["structuredContent"]["stdout"],
        json!("prefix\u{fffd}suffix\n")
    );

    let strict_args = json!({
        "command": command,
        "working_dir": dir.path(),
        "on_overflow": "error",
        "max_output_bytes": 8192,
    });
    let strict = call_tool(&toolset, "exec", strict_args, true).await;
    assert!(is_error(&strict), "{strict}");
    assert!(strict.get("structuredContent").is_none(), "{strict}");
    let text = result_text(&strict);
    for needle in [
        "invalid UTF-8",
        "status: exited",
        "exit_code: 7",
        "read_exec_log",
    ] {
        assert!(text.contains(needle), "missing {needle}: {text}");
    }
    let _ = execution_id(&strict);
}

#[tokio::test]
async fn script_read_exec_log_rejects_invalid_utf8_unlike_lossy_fallback() {
    let (dir, server) = fixture();
    let toolset = BashToolset::from_server(server);
    let id = make_log(&toolset, dir.path(), "printf 'valid\\n\\377\\n'").await;

    let ordinary_args = json!({ "execution_id": id, "stream": "stdout" });
    let ordinary = call_tool(&toolset, "read_exec_log", ordinary_args, true).await;
    assert!(!is_error(&ordinary), "{ordinary}");
    assert_eq!(
        ordinary["structuredContent"]["text"],
        json!("valid\n\u{fffd}\n")
    );

    let strict_args = json!({
        "execution_id": id,
        "stream": "stdout",
        "on_overflow": "error",
    });
    let err = invoke_tool(&toolset, "read_exec_log", strict_args, true)
        .await
        .unwrap_err();
    assert!(
        matches!(err, ToolInvokeError::Recoverable(ref msg) if msg.contains("cannot read complete retained log")),
        "{err:?}"
    );
}
