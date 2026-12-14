use super::{call_tool, fixture, is_error, json, line_range, make_log, result_text, BashToolset};

#[tokio::test]
async fn strict_retained_log_over_200_lines_positive_offset_omitted_limit() {
    let (dir, server) = fixture();
    let toolset = BashToolset::from_server(server);
    let id = make_log(&toolset, dir.path(), "seq 1 250").await;
    let expected_script = line_range(2..=250);
    let expected_model: String = (2..=250)
        .map(|n| format!("{n}: {n}"))
        .collect::<Vec<_>>()
        .join("\n");

    for script in [false, true] {
        let args = json!({
            "execution_id": id,
            "stream": "stdout",
            "offset": 2,
            "on_overflow": "error",
            "max_output_bytes": 65536,
        });
        let result = call_tool(&toolset, "read_exec_log", args, script).await;
        assert!(!is_error(&result), "script={script}: {result}");
        if script {
            let sc = &result["structuredContent"];
            assert_eq!(sc["text"], json!(expected_script));
            assert_eq!(sc["start_line"], json!(2));
            assert_eq!(sc["end_line"], json!(250));
            assert_eq!(sc["total_lines"], json!(250));
            assert_eq!(sc["notes"], json!([]));
        } else {
            assert_eq!(result_text(&result), expected_model);
            let summary = result["content"][1]["text"].as_str().unwrap_or_default();
            assert!(summary.contains("250 lines"), "{result}");
        }
    }
}

#[tokio::test]
async fn strict_retained_log_rejects_regex_eval_failure_with_valid_control() {
    let (dir, server) = fixture();
    let toolset = BashToolset::from_server(server);
    let failing_line = format!("{}bc", "a".repeat(64));
    let pattern = r"^(a|aa)+(?=b)b$";
    let compiled = fancy_regex::Regex::new(pattern).unwrap();
    assert!(compiled.is_match(&failing_line).is_err());
    assert!(compiled.is_match("ab").unwrap());

    let command = format!("printf '%s\\nab\\n' '{failing_line}'");
    let id = make_log(&toolset, dir.path(), &command).await;

    for script in [false, true] {
        let strict_args = json!({
            "execution_id": id,
            "stream": "stdout",
            "grep": pattern,
            "on_overflow": "error",
            "max_output_bytes": 8192,
        });
        let strict = call_tool(&toolset, "read_exec_log", strict_args, script).await;
        assert!(is_error(&strict), "script={script}: {strict}");
        assert!(strict.get("structuredContent").is_none(), "{strict}");
        assert!(
            result_text(&strict)
                .contains("Cannot certify complete log selection: grep evaluation failed"),
            "script={script}: {strict}"
        );

        let ordinary_args = json!({ "execution_id": id, "stream": "stdout", "grep": pattern });
        let ordinary = call_tool(&toolset, "read_exec_log", ordinary_args, script).await;
        assert!(!is_error(&ordinary), "script={script}: {ordinary}");
        if script {
            assert_eq!(ordinary["structuredContent"]["text"], json!("ab\n"));
            assert!(ordinary["structuredContent"]["notes"]
                .to_string()
                .contains("grep evaluation error:"));
        } else {
            let text = result_text(&ordinary);
            assert!(
                text.contains("2: ab") && text.contains("grep evaluation error:"),
                "{text}"
            );
        }

        let valid_args = json!({
            "execution_id": id,
            "stream": "stdout",
            "grep": "^ab$",
            "on_overflow": "error",
            "max_output_bytes": 8192,
        });
        let valid = call_tool(&toolset, "read_exec_log", valid_args, script).await;
        assert!(!is_error(&valid), "script={script}: {valid}");
        if script {
            let sc = &valid["structuredContent"];
            assert_eq!(sc["text"], json!("ab\n"));
            assert_eq!(sc["start_line"], json!(2));
            assert_eq!(sc["end_line"], json!(2));
            assert_eq!(sc["total_lines"], json!(1));
            assert_eq!(sc["notes"], json!([]));
        } else {
            assert_eq!(result_text(&valid), "2: ab");
        }
    }
}
