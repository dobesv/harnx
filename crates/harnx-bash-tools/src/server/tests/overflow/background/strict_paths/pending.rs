use super::{call, extract_field, fixture, json, spawn_params, text, text_content, BashToolset};

#[tokio::test]
async fn strict_pending_fit_and_over_budget_keep_running_without_exit_code() {
    let (dir, server) = fixture();
    let spawned = server
        .spawn_impl(spawn_params("printf ready > ready; sleep 120", dir.path()))
        .await
        .unwrap();
    let id = extract_field(&text_content(&spawned), "execution_id");
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
    while !dir.path().join("ready").exists() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "spawn never reached running handshake"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let toolset = BashToolset::from_server(server);
    for (script, tool) in [
        (false, "wait"),
        (false, "status"),
        (true, "wait"),
        (true, "status"),
    ] {
        for cap in [8192, 1] {
            let result = call(&toolset, tool, json!({"execution_id":id,"on_overflow":"error","max_output_bytes":cap,"diff":"none"}), script, true).await.unwrap();
            assert_eq!(
                result["isError"] == true,
                cap == 1,
                "{tool} script={script}: {result}"
            );
            if cap == 8192 && script {
                let fields = &result["structuredContent"];
                assert_eq!(fields["status"], "running");
                assert_eq!(fields["execution_id"], id);
                assert!(fields.get("exit_code").is_none(), "{fields}");
            } else {
                let output = text(&result);
                assert!(output.contains("status: running"), "{output}");
                assert!(output.contains(&id), "{output}");
                if cap == 1 {
                    assert!(output.contains("exit_code: null"), "{output}");
                } else {
                    assert!(!output.contains("exit_code:"), "{output}");
                }
            }
        }
    }
    call(
        &toolset,
        "terminate",
        json!({"execution_id":id,"signal":"SIGKILL"}),
        false,
        false,
    )
    .await
    .unwrap();
    call(
        &toolset,
        "wait",
        json!({"execution_id":id,"seconds":30,"diff":"none"}),
        false,
        false,
    )
    .await
    .unwrap();
}
