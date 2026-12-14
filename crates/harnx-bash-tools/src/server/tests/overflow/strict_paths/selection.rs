use super::{
    call_tool, fixture, is_error, json, line_range, result_text, stdout_frame, BashToolset,
};

#[tokio::test]
async fn command_opts_strict_large_and_one_sided_windows_match_exact_content() {
    let (dir, server) = fixture();
    let toolset = BashToolset::from_server(server);
    let all_lines = line_range(1..=1100);
    let head_lines = line_range(1..=3);
    let tail_lines = line_range(1098..=1100);

    for (head, tail, expected) in [
        (None, None, all_lines.as_str()),
        (Some(3), None, head_lines.as_str()),
        (None, Some(3), tail_lines.as_str()),
    ] {
        for script in [false, true] {
            let mut args = json!({
                "command": "seq 1 1100",
                "working_dir": dir.path(),
                "on_overflow": "error",
            });
            if let Some(h) = head {
                args["head_lines"] = json!(h);
            }
            if let Some(t) = tail {
                args["tail_lines"] = json!(t);
            }
            let result = call_tool(&toolset, "exec", args, script).await;
            assert!(
                !is_error(&result),
                "script={script} head={head:?} tail={tail:?}: {result}"
            );
            if script {
                assert_eq!(result["structuredContent"]["stdout"], json!(expected));
                assert_eq!(result["structuredContent"]["notes"], json!([]));
            } else {
                let text = result_text(&result);
                assert!(
                    text.contains(&stdout_frame(expected)),
                    "script=false head={head:?} tail={tail:?}: {text}"
                );
            }
        }
    }
}
