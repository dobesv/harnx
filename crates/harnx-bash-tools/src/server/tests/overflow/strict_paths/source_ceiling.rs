use super::{call_tool, fixture, invoke_tool, is_error, json, make_log, BashToolset};
use crate::server::retained_stream::MAX_STRICT_SOURCE_BYTES;
use harnx_toolset::ToolInvokeError;
use std::io::Write;

#[tokio::test]
async fn strict_retained_source_ceiling_is_independent_of_selected_window_and_delivery_cap() {
    let (dir, server) = fixture();
    let toolset = BashToolset::from_server(server.clone());
    let id = make_log(&toolset, dir.path(), "printf seed").await;
    for stream in ["stdout", "stderr"] {
        let path = server.resolve_log_path(&id, stream).unwrap();
        std::fs::write(&path, vec![b'x'; MAX_STRICT_SOURCE_BYTES]).unwrap();
        let args = json!({
            "execution_id": id, "stream": stream, "head_lines": 0,
            "on_overflow": "error", "max_output_bytes": 4096,
        });
        for script in [false, true] {
            let exact = call_tool(&toolset, "read_exec_log", args.clone(), script).await;
            assert!(!is_error(&exact), "script={script}: {exact}");
            if script {
                assert_eq!(exact["structuredContent"]["text"], "");
            } else {
                assert_eq!(exact["content"][0]["text"], "");
            }
        }
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"x")
            .unwrap();
        for script in [false, true] {
            // Raising the output budget cannot bypass the independent input cap.
            let mut oversized = args.clone();
            oversized["max_output_bytes"] = json!(MAX_STRICT_SOURCE_BYTES * 2);
            let error = invoke_tool(&toolset, "read_exec_log", oversized, script)
                .await
                .unwrap_err();
            let ToolInvokeError::Recoverable(message) = error else {
                panic!("wrong error kind: {error:?}");
            };
            for expected in [
                "4194304-byte input ceiling",
                "max_output_bytes does not raise",
                "on_overflow=head_tail",
                &id,
                &format!("{stream}.log"),
            ] {
                assert!(message.contains(expected), "script={script}: {message}");
            }
            let mut ordinary_args = args.clone();
            ordinary_args["on_overflow"] = json!("head_tail");
            ordinary_args["offset"] = json!(1);
            ordinary_args["limit"] = json!(1);
            let ordinary = call_tool(&toolset, "read_exec_log", ordinary_args, script).await;
            assert!(!is_error(&ordinary), "script={script}: {ordinary}");
        }
    }
}
