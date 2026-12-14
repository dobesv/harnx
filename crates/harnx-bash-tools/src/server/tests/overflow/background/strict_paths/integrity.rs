use super::{call, finished, fixture, json, text, BashToolset};

#[tokio::test]
async fn strict_script_background_rejects_invalid_utf8_and_unreadable_retained_streams() {
    let (dir, server) = fixture();
    let id = finished(&server, dir.path(), "printf complete; exit 7").await;
    let entry = server
        .inner
        .spawned
        .lock()
        .await
        .entries
        .get(&id)
        .unwrap()
        .clone();
    let toolset = BashToolset::from_server(server);
    for path in [&entry.stdout_log_path, &entry.stderr_log_path] {
        for unreadable in [false, true] {
            if unreadable {
                std::fs::remove_file(path).unwrap();
            } else {
                std::fs::write(path, [0xff]).unwrap();
            }
            for tool in ["wait", "status"] {
                let result = call(&toolset, tool, json!({"execution_id":id,"on_overflow":"error","max_output_bytes":8192,"diff":"none"}), true, false).await.unwrap();
                assert_eq!(
                    result["isError"], true,
                    "{tool} unreadable={unreadable}: {result}"
                );
                assert!(
                    result.get("structuredContent").is_none(),
                    "lossy output was certified: {result}"
                );
                let diagnostic = text(&result);
                for expected in [
                    "retained log could not be read completely",
                    "status: exited",
                    "exit_code: 7",
                    &id,
                    "read_exec_log",
                ] {
                    assert!(
                        diagnostic.contains(expected),
                        "{expected} missing: {diagnostic}"
                    );
                }
            }
            std::fs::write(path, "complete").unwrap();
        }
    }
}
