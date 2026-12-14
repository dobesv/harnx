use super::{call_tool, fixture, is_error, json, make_markdown_log, result_text, BashToolset};

#[tokio::test]
async fn structural_log_outline_forwards_strict_mode_on_partial_fit() {
    let (dir, server) = fixture();
    let toolset = BashToolset::from_server(server);
    let id = make_markdown_log(&toolset, dir.path()).await;

    for (script, outline_cap) in [(false, 180usize), (true, 750usize)] {
        let auto_args = json!({
            "execution_id": id,
            "stream": "stdout",
            "view": "outline",
            "language": "markdown",
            "on_overflow": "auto",
            "max_output_bytes": outline_cap,
        });
        let auto_outline = call_tool(&toolset, "read_exec_log", auto_args, script).await;
        assert!(!is_error(&auto_outline), "script={script}: {auto_outline}");
        if script {
            let sc = &auto_outline["structuredContent"];
            assert!(
                !sc["entries"].as_array().unwrap().is_empty(),
                "{auto_outline}"
            );
            assert!(
                sc["omitted_entries"].as_u64().unwrap() > 0,
                "{auto_outline}"
            );
        } else {
            assert!(
                result_text(&auto_outline).contains("more entries"),
                "{auto_outline}"
            );
        }

        let strict_args = json!({
            "execution_id": id,
            "stream": "stdout",
            "view": "outline",
            "language": "markdown",
            "on_overflow": "error",
            "max_output_bytes": outline_cap,
        });
        let strict_outline = call_tool(&toolset, "read_exec_log", strict_args, script).await;
        assert!(
            is_error(&strict_outline),
            "script={script}: {strict_outline}"
        );
        assert!(
            strict_outline.get("structuredContent").is_none(),
            "{strict_outline}"
        );
        assert!(
            result_text(&strict_outline).contains("exceeds byte/entry safety limits"),
            "{strict_outline}"
        );

        let full_args = json!({
            "execution_id": id,
            "stream": "stdout",
            "view": "outline",
            "language": "markdown",
            "on_overflow": "error",
            "max_output_bytes": 16384,
        });
        let full_outline = call_tool(&toolset, "read_exec_log", full_args, script).await;
        assert!(!is_error(&full_outline), "script={script}: {full_outline}");
        if script {
            assert_eq!(
                full_outline["structuredContent"]["omitted_entries"],
                json!(0)
            );
        } else {
            assert!(
                result_text(&full_outline).contains("Section 6"),
                "{full_outline}"
            );
        }
    }
}

#[tokio::test]
async fn structural_log_select_forwards_strict_mode_on_partial_fit() {
    let (dir, server) = fixture();
    let toolset = BashToolset::from_server(server);
    let id = make_markdown_log(&toolset, dir.path()).await;

    for script in [false, true] {
        let partial_args = json!({
            "execution_id": id,
            "stream": "stdout",
            "select": "Section 1",
            "language": "markdown",
            "on_overflow": "head_tail",
            "max_output_bytes": 70,
        });
        let partial_select = call_tool(&toolset, "read_exec_log", partial_args, script).await;
        assert!(
            !is_error(&partial_select),
            "script={script}: {partial_select}"
        );
        if script {
            let sc = &partial_select["structuredContent"];
            assert!(!sc["text"].as_str().unwrap().is_empty(), "{partial_select}");
            assert!(
                sc["notes"].to_string().contains("Selection truncated"),
                "{partial_select}"
            );
        } else {
            let text = result_text(&partial_select);
            assert!(
                text.contains("Section 1") && text.contains("Selection truncated"),
                "{partial_select}"
            );
        }

        let strict_args = json!({
            "execution_id": id,
            "stream": "stdout",
            "select": "Section 1",
            "language": "markdown",
            "on_overflow": "error",
            "max_output_bytes": 70,
        });
        let strict_select = call_tool(&toolset, "read_exec_log", strict_args, script).await;
        assert!(is_error(&strict_select), "script={script}: {strict_select}");
        assert!(
            strict_select.get("structuredContent").is_none(),
            "{strict_select}"
        );
        assert!(
            result_text(&strict_select).contains("selected source exceeds byte budget"),
            "{strict_select}"
        );

        let full_args = json!({
            "execution_id": id,
            "stream": "stdout",
            "select": "Section 1",
            "language": "markdown",
            "on_overflow": "error",
            "max_output_bytes": 8192,
        });
        let full_select = call_tool(&toolset, "read_exec_log", full_args, script).await;
        assert!(!is_error(&full_select), "script={script}: {full_select}");
        if script {
            let body = full_select["structuredContent"]["text"].as_str().unwrap();
            assert!(body.contains("line 4 of section 1"), "{full_select}");
        } else {
            assert!(
                result_text(&full_select).contains("line 4 of section 1"),
                "{full_select}"
            );
        }
    }
}
