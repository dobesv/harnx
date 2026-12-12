use super::{call_tool, fixture, invoke_tool, is_error, json, make_log, result_text, BashToolset};
use helpers::{assert_exec_selected, log_args};
use serde_json::Value;

#[tokio::test]
async fn strict_selected_integrity_model_tail_keeps_proved_raw_rows_without_changing_valid_formatting(
) {
    let (dir, server) = fixture();
    let toolset = BashToolset::from_server(server);
    for (command, expected) in [
        ("printf '\\377\\n\\001'", ""),
        // Valid sources retain their existing sanitize-before-window formatting.
        ("printf 'valid\\n\\001'", "valid\n"),
    ] {
        let result = call_tool(&toolset, "exec", json!({
            "command":command,"working_dir":dir.path(),"on_overflow":"error","tail_lines":1,"max_output_bytes":8192,"diff":"none",
        }), false).await;
        assert!(!is_error(&result), "{result}");
        assert!(
            result_text(&result).contains(&helpers::stream_frame("stdout", expected)),
            "{result}"
        );
    }
}

#[tokio::test]
async fn strict_selected_integrity_exec_validates_only_selected_raw_rows_in_both_styles() {
    let (dir, server) = fixture();
    let toolset = BashToolset::from_server(server);
    for script in [false, true] {
        for (stream, redirect) in [("stdout", ""), ("stderr", " >&2")] {
            for (window, expected) in [
                (json!({"head_lines": 1}), "α\r\n"),
                (json!({"tail_lines": 1}), "ω"),
                (json!({"head_lines": 1, "tail_lines": 1}), "α\r\nω"),
                (json!({"head_lines": 0}), ""),
                (json!({"tail_lines": 0}), ""),
            ] {
                let mut args = json!({
                    "command": format!("printf 'α\\r\\n\\377\\nω'{redirect}; exit 7"),
                    "working_dir": dir.path(), "on_overflow": "error", "max_output_bytes": 8192,
                    "diff": "none",
                });
                args.as_object_mut()
                    .unwrap()
                    .extend(window.as_object().unwrap().clone());
                let result = call_tool(&toolset, "exec", args, script).await;
                assert_exec_selected(&result, stream, expected, script);
            }
            for window in [
                json!({}),
                json!({"head_lines": 2}),
                json!({"tail_lines": 2}),
            ] {
                let mut args = json!({
                    "command": format!("printf 'α\\n\\377\\nω'{redirect}; exit 7"),
                    "working_dir": dir.path(), "on_overflow": "error", "max_output_bytes": 8192,
                    "diff": "none",
                });
                args.as_object_mut()
                    .unwrap()
                    .extend(window.as_object().unwrap().clone());
                let result = call_tool(&toolset, "exec", args, script).await;
                assert!(is_error(&result), "{result}");
                for needle in ["invalid UTF-8", "exit_code: 7", "read_exec_log"] {
                    assert!(result_text(&result).contains(needle), "{result}");
                }
            }
        }
    }
}

#[tokio::test]
async fn strict_selected_integrity_retained_positional_windows_preserve_rows_and_zero_contracts() {
    let (dir, server) = fixture();
    let toolset = BashToolset::from_server(server);
    let id = make_log(
        &toolset,
        dir.path(),
        "printf 'α\\r\\n\\377\\nω'; printf 'α\\r\\n\\377\\nω' >&2",
    )
    .await;
    for script in [false, true] {
        for stream in ["stdout", "stderr"] {
            for (window, expected, first, last) in [
                (json!({"limit":1}), "α\n", json!(1), json!(1)),
                (json!({"offset":3}), "ω\n", json!(3), json!(3)),
                (json!({"offset":2,"tail":1}), "ω\n", json!(3), json!(3)),
                (
                    json!({"head_lines":1,"tail_lines":1}),
                    "α\nω\n",
                    json!(1),
                    json!(3),
                ),
                (json!({"head_lines":0}), "", Value::Null, Value::Null),
                (json!({"tail":0}), "", Value::Null, Value::Null),
                // Retained log limit=0 historically clamps to one, unlike head/tail zero.
                (json!({"limit":0}), "α\n", json!(1), json!(1)),
            ] {
                let args = log_args(&id, stream, window);
                let result = call_tool(&toolset, "read_exec_log", args, script).await;
                assert!(!is_error(&result), "{result}");
                if script {
                    let fields = &result["structuredContent"];
                    assert_eq!(fields["text"], expected, "{result}");
                    assert_eq!(fields["total_lines"], 3);
                    assert_eq!(fields["start_line"], first);
                    assert_eq!(fields["end_line"], last);
                } else {
                    assert_eq!(
                        result_text(&result),
                        expected.trim_end_matches('\n'),
                        "{result}"
                    );
                }
            }
        }
    }
}

#[tokio::test]
async fn strict_selected_integrity_retained_rejects_selected_malformed_and_ambiguous_grep() {
    let (dir, server) = fixture();
    let toolset = BashToolset::from_server(server);
    let id = make_log(&toolset, dir.path(), "printf 'α\\n\\377\\nω'").await;
    for script in [false, true] {
        for window in [
            json!({}),
            json!({"offset":2,"limit":1}),
            json!({"head_lines":2}),
            json!({"tail":2}),
            json!({"grep":"α","head_lines":1}),
            json!({"grep":"absent","head_lines":0}),
        ] {
            let error = invoke_tool(
                &toolset,
                "read_exec_log",
                log_args(&id, "stdout", window),
                script,
            )
            .await
            .unwrap_err();
            assert!(format!("{error:?}").contains("invalid UTF-8"), "{error:?}");
        }
        for window in [json!({"offset":0}), json!({"offset":4})] {
            let result = invoke_tool(
                &toolset,
                "read_exec_log",
                log_args(&id, "stdout", window),
                script,
            )
            .await;
            assert!(result.as_ref().map_or(true, is_error), "{result:?}");
        }
        let numbered = call_tool(&toolset, "read_exec_log", json!({
            "execution_id":id,"stream":"stdout","on_overflow":"error","offset":3,"line_numbers":true,
        }), script).await;
        let text = if script {
            numbered["structuredContent"]["text"].as_str().unwrap()
        } else {
            result_text(&numbered)
        };
        assert_eq!(text.trim_end_matches('\n'), "3: ω");
    }
}

#[cfg(test)]
mod helpers {
    use super::*;
    pub(super) fn stream_frame(stream: &str, text: &str) -> String {
        format!("<!-- start {stream} -->\n```\n{text}\n```\n<!-- end {stream} -->")
    }

    pub(super) fn log_args(id: &str, stream: &str, window: Value) -> Value {
        let mut args =
            json!({"execution_id":id,"stream":stream,"on_overflow":"error","line_numbers":false});
        args.as_object_mut()
            .unwrap()
            .extend(window.as_object().unwrap().clone());
        args
    }

    pub(super) fn assert_exec_selected(result: &Value, stream: &str, expected: &str, script: bool) {
        assert!(!is_error(result), "{result}");
        if script {
            assert_eq!(result["structuredContent"][stream], expected, "{result}");
            assert_eq!(result["structuredContent"]["exit_code"], 7);
        } else {
            assert!(
                result_text(result).contains(&stream_frame(stream, expected)),
                "{result}"
            );
            assert!(result_text(result).contains("exit_code: 7"), "{result}");
        }
    }
}
