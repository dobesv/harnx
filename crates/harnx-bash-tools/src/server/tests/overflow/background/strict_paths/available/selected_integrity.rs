use super::helpers::{assert_strict_error, spawn_ready};
use super::{call, fixture, json, text, BashToolset, Value};
use helpers::check_report;

#[tokio::test]
async fn strict_selected_integrity_running_and_finished_share_native_stream_guards() {
    let (dir, server) = fixture();
    let toolset = BashToolset::from_server(server);
    let command = "printf 'α\\r\\n\\377\\nω'; printf 'α\\r\\n\\377\\nω' >&2; touch ready; while [ ! -e release ]; do sleep 0.01; done; exit 7";
    let (id, _, _) = spawn_ready(&toolset, dir.path(), command).await;
    for running in [true, false] {
        if !running {
            std::fs::write(dir.path().join("release"), "").unwrap();
            let result = call(
                &toolset,
                "wait",
                json!({"execution_id":id,"seconds":30,"diff":"none"}),
                true,
                false,
            )
            .await
            .unwrap();
            assert_eq!(result["structuredContent"]["exit_code"], 7, "{result}");
        }
        for script in [false, true] {
            for tool in ["status", "wait"] {
                check_report(&toolset, &id, tool, script, running).await;
            }
        }
    }
}

#[cfg(test)]
mod helpers {
    use super::*;

    pub(super) async fn check_report(
        toolset: &BashToolset,
        id: &str,
        tool: &str,
        script: bool,
        running: bool,
    ) {
        let args = json!({"execution_id":id,"head_lines":1,"tail_lines":1,"on_overflow":"error","max_output_bytes":8192,"diff":"none"});
        let selected = call(toolset, tool, args, script, running && tool == "wait")
            .await
            .unwrap();
        assert_selected(&selected, id, script, running);
        for window in [
            json!({}),
            json!({"head_lines":2}),
            json!({"tail_lines":2}),
            json!({"grep":"α","head_lines":1}),
            json!({"grep":"absent","head_lines":0}),
        ] {
            let mut args = json!({"execution_id":id,"on_overflow":"error","max_output_bytes":8192,"diff":"none"});
            args.as_object_mut()
                .unwrap()
                .extend(window.as_object().unwrap().clone());
            let result = call(toolset, tool, args, script, running && tool == "wait")
                .await
                .unwrap();
            assert_strict_error(
                &result,
                id,
                if running {
                    ("running", "null")
                } else {
                    ("exited", "7")
                },
                &["retained log could not be read completely"],
            );
            assert!(text(&result).to_lowercase().contains("utf-8"), "{result}");
        }
        let empty = call(toolset, tool, json!({"execution_id":id,"head_lines":0,"on_overflow":"error","max_output_bytes":8192,"diff":"none"}), script, running && tool == "wait").await.unwrap();
        assert_ne!(empty["isError"], true, "{empty}");
        if script {
            let field = if running {
                "available_stdout"
            } else {
                "stdout"
            };
            assert_eq!(empty["structuredContent"][field], "", "{empty}");
        }
    }
    fn assert_selected(result: &Value, id: &str, script: bool, running: bool) {
        assert_ne!(result["isError"], true, "{result}");
        if script {
            let fields = &result["structuredContent"];
            assert_eq!(fields["execution_id"], id);
            assert!(fields["stdout_log_path"].is_string());
            assert!(fields["stderr_log_path"].is_string());
            for stream in ["stdout", "stderr"] {
                let field = if running {
                    format!("available_{stream}")
                } else {
                    stream.into()
                };
                assert_eq!(fields[&field], "α\r\nω", "{result}");
            }
            if running {
                assert_eq!(fields["status"], "running");
                assert!(fields.get("exit_code").is_none());
                assert!(fields.get("stdout").is_none());
            } else {
                assert_eq!(fields["exit_code"], 7);
            }
        } else {
            let output = text(result);
            for stream in ["stdout", "stderr"] {
                assert!(
                    output.contains(&format!("<!-- start {stream} -->\n```\nα\r\nω\n```")),
                    "{result}"
                );
            }
        }
    }
}
