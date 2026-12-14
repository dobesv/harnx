use super::{call, fixture, json, text, BashToolset, Value};
use std::path::Path;
use std::time::Duration;

#[cfg(test)]
pub(super) mod helpers {
    use super::*;

    pub(super) async fn spawn_ready(
        toolset: &BashToolset,
        dir: &Path,
        command: &str,
    ) -> (String, String, String) {
        let spawned = call(
            toolset,
            "spawn",
            json!({"command": command, "working_dir": dir, "diff": "none"}),
            true,
            false,
        )
        .await
        .unwrap();
        assert_ne!(spawned["isError"], true, "{spawned}");
        let sc = &spawned["structuredContent"];
        let id = sc["execution_id"].as_str().unwrap().to_string();
        let out_path = sc["stdout_log_path"].as_str().unwrap().to_string();
        let err_path = sc["stderr_log_path"].as_str().unwrap().to_string();

        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        while !dir.join("ready").exists() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "spawn never reached running handshake"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        (id, out_path, err_path)
    }

    pub(super) async fn cleanup_running(toolset: &BashToolset, id: &str) {
        let term = call(
            toolset,
            "terminate",
            json!({"execution_id": id, "signal": "SIGKILL"}),
            false,
            false,
        )
        .await
        .unwrap();
        assert_ne!(term["isError"], true, "{term}");
        let waited = call(
            toolset,
            "wait",
            json!({"execution_id": id, "seconds": 30, "diff": "none"}),
            true,
            false,
        )
        .await
        .unwrap();
        assert_eq!(waited["structuredContent"]["status"], "exited", "{waited}");
    }

    pub(super) fn assert_status_only_pending(
        result: &Value,
        id: &str,
        paths: (&str, &str),
        expect_stopped_by: bool,
    ) {
        assert_ne!(result["isError"], true, "{result}");
        let fields = &result["structuredContent"];
        assert_eq!(fields["execution_id"], id, "{fields}");
        assert_eq!(fields["status"], "running", "{fields}");
        assert_eq!(fields["stdout_log_path"], paths.0, "{fields}");
        assert_eq!(fields["stderr_log_path"], paths.1, "{fields}");
        assert!(fields["running_for_secs"].is_u64(), "{fields}");
        assert!(fields.get("exit_code").is_none(), "{fields}");
        assert!(fields.get("stdout").is_none(), "{fields}");
        assert!(fields.get("stderr").is_none(), "{fields}");
        assert!(fields.get("available_stdout").is_none(), "{fields}");
        assert!(fields.get("available_stderr").is_none(), "{fields}");
        if expect_stopped_by {
            assert_eq!(fields["stopped_by"], "new_message", "{fields}");
        } else {
            assert!(fields.get("stopped_by").is_none(), "{fields}");
        }
        let notes = fields["notes"].as_array().unwrap();
        assert!(
            notes
                .iter()
                .any(|n| n == "still running; stdout is its status as JSON"),
            "{notes:?}"
        );
    }

    pub(super) fn assert_strict_error(
        result: &Value,
        id: &str,
        state: (&str, &str),
        needles: &[&str],
    ) {
        assert_eq!(result["isError"], true, "{result}");
        assert!(result.get("structuredContent").is_none(), "{result}");
        let diagnostic = text(result);
        for expected in [
            &format!("status: {}", state.0),
            &format!("exit_code: {}", state.1),
            id,
            "read_exec_log",
        ] {
            assert!(
                diagnostic.contains(expected),
                "missing {expected}: {diagnostic}"
            );
        }
        for needle in needles {
            assert!(
                diagnostic.contains(needle),
                "missing {needle}: {diagnostic}"
            );
        }
    }

    pub(super) fn assert_strict_running_selected(
        result: &Value,
        id: &str,
        paths: (&str, &str),
        expected: (&str, &str),
        expect_stopped_by: bool,
    ) {
        assert_ne!(result["isError"], true, "{result}");
        let fields = &result["structuredContent"];
        assert_eq!(fields["execution_id"], id, "{fields}");
        assert_eq!(fields["status"], "running", "{fields}");
        assert_eq!(fields["stdout_log_path"], paths.0, "{fields}");
        assert_eq!(fields["stderr_log_path"], paths.1, "{fields}");
        assert!(fields["running_for_secs"].is_u64(), "{fields}");
        assert!(fields.get("exit_code").is_none(), "{fields}");
        assert!(fields.get("stdout").is_none(), "{fields}");
        assert!(fields.get("stderr").is_none(), "{fields}");
        assert_eq!(fields["available_stdout"], expected.0, "{fields}");
        assert_eq!(fields["available_stderr"], expected.1, "{fields}");
        if expect_stopped_by {
            assert_eq!(fields["stopped_by"], "new_message", "{fields}");
        } else {
            assert!(fields.get("stopped_by").is_none(), "{fields}");
        }
        let notes = fields["notes"].as_array().unwrap();
        assert!(
            notes.iter().any(|n| {
                n.as_str().is_some_and(|s| {
                    s.contains("available") && s.contains("retained") && s.contains("read time")
                })
            }),
            "{notes:?}"
        );
    }

    pub(super) async fn assert_grep_eval_case(
        pattern: &str,
        failing_line: &str,
        fail_stderr: bool,
    ) {
        let (dir, server) = fixture();
        let failing_payload = format!("ab\n{failing_line}\n");
        let (out_data, err_data) = if fail_stderr {
            ("ab\n".to_string(), failing_payload)
        } else {
            (failing_payload, "ab\n".to_string())
        };
        std::fs::write(dir.path().join("stdout.txt"), out_data).unwrap();
        std::fs::write(dir.path().join("stderr.txt"), err_data).unwrap();
        let toolset = BashToolset::from_server(server);
        let (id, out_path, err_path) = spawn_ready(
            &toolset,
            dir.path(),
            "cat stdout.txt; cat stderr.txt >&2; printf ready > ready.tmp && mv ready.tmp ready; sleep 120",
        )
        .await;
        for (tool, stop_wait) in [("wait", true), ("status", false)] {
            let nonstrict = call(
                &toolset,
                tool,
                json!({"execution_id": id, "grep": pattern, "max_output_bytes": 8192, "diff": "none"}),
                true,
                stop_wait,
            )
            .await
            .unwrap();
            assert_status_only_pending(&nonstrict, &id, (&out_path, &err_path), stop_wait);
            let strict = call(
                &toolset,
                tool,
                json!({"execution_id": id, "on_overflow": "error", "grep": pattern, "max_output_bytes": 8192, "diff": "none"}),
                true,
                stop_wait,
            )
            .await
            .unwrap();
            assert_strict_error(
                &strict,
                &id,
                ("running", "null"),
                &["grep evaluation failed"],
            );
        }
        let recovered = call(
            &toolset,
            "status",
            json!({"execution_id": id, "on_overflow": "error", "grep": "^ab$", "max_output_bytes": 8192, "diff": "none"}),
            true,
            false,
        )
        .await
        .unwrap();
        assert_strict_running_selected(
            &recovered,
            &id,
            (&out_path, &err_path),
            ("ab\n", "ab\n"),
            false,
        );
        cleanup_running(&toolset, &id).await;
    }
}

use helpers::{
    assert_grep_eval_case, assert_status_only_pending, assert_strict_error,
    assert_strict_running_selected, cleanup_running, spawn_ready,
};

#[tokio::test]
async fn strict_pending_script_selects_available_streams_and_preserves_nonstrict() {
    let (dir, server) = fixture();
    std::fs::write(
        dir.path().join("stdout.txt"),
        "omit-out-0\nkeep-out-1\nkeep-out-2\nkeep-out-3\nkeep-out-4\nomit-out-5\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("stderr.txt"),
        "omit-err-0\nkeep-err-1\nkeep-err-2\nkeep-err-3\nkeep-err-4\nomit-err-5\n",
    )
    .unwrap();
    let toolset = BashToolset::from_server(server);
    let (id, out_path, err_path) = spawn_ready(
        &toolset,
        dir.path(),
        "cat stdout.txt; cat stderr.txt >&2; printf ready > ready.tmp && mv ready.tmp ready; sleep 120",
    )
    .await;

    for (tool, stop_wait) in [("wait", true), ("status", false)] {
        let nonstrict = call(
            &toolset,
            tool,
            json!({"execution_id": id, "grep": "^keep", "head_lines": 1, "tail_lines": 1, "max_output_bytes": 8192, "diff": "none"}),
            true,
            stop_wait,
        )
        .await
        .unwrap();
        assert_status_only_pending(&nonstrict, &id, (&out_path, &err_path), stop_wait);

        let strict = call(
            &toolset,
            tool,
            json!({"execution_id": id, "on_overflow": "error", "grep": "^keep", "head_lines": 1, "tail_lines": 1, "max_output_bytes": 8192, "diff": "none"}),
            true,
            stop_wait,
        )
        .await
        .unwrap();
        assert_strict_running_selected(
            &strict,
            &id,
            (&out_path, &err_path),
            ("keep-out-1\nkeep-out-4\n", "keep-err-1\nkeep-err-4\n"),
            stop_wait,
        );
    }

    cleanup_running(&toolset, &id).await;
}

#[tokio::test]
async fn strict_pending_script_overflow_fails_when_status_only_fits_and_keeps_running() {
    let (dir, server) = fixture();
    let line = "payload-line-0123456789\n";
    std::fs::write(dir.path().join("stdout.txt"), line.repeat(900)).unwrap();
    std::fs::write(dir.path().join("stderr.txt"), "err-line\n").unwrap();
    let toolset = BashToolset::from_server(server);
    let (id, out_path, err_path) = spawn_ready(
        &toolset,
        dir.path(),
        "cat stdout.txt; cat stderr.txt >&2; printf ready > ready.tmp && mv ready.tmp ready; sleep 120",
    )
    .await;

    for (tool, stop_wait) in [("wait", true), ("status", false)] {
        let nonstrict = call(
            &toolset,
            tool,
            json!({"execution_id": id, "max_output_bytes": 8192, "diff": "none"}),
            true,
            stop_wait,
        )
        .await
        .unwrap();
        assert_status_only_pending(&nonstrict, &id, (&out_path, &err_path), stop_wait);

        let strict = call(
            &toolset,
            tool,
            json!({"execution_id": id, "on_overflow": "error", "max_output_bytes": 8192, "diff": "none"}),
            true,
            stop_wait,
        )
        .await
        .unwrap();
        assert_strict_error(
            &strict,
            &id,
            ("running", "null"),
            &["Output overflow (on_overflow=error)", "8192"],
        );
    }

    let narrowed = call(
        &toolset,
        "status",
        json!({"execution_id": id, "on_overflow": "error", "head_lines": 1, "max_output_bytes": 8192, "diff": "none"}),
        true,
        false,
    )
    .await
    .unwrap();
    assert_strict_running_selected(
        &narrowed,
        &id,
        (&out_path, &err_path),
        (line, "err-line\n"),
        false,
    );

    cleanup_running(&toolset, &id).await;
}

#[tokio::test]
async fn strict_pending_script_surfaces_grep_eval_failure_and_keeps_running() {
    let failing_line = format!("{}bc", "a".repeat(64));
    let pattern = r"^(a|aa)+(?=b)b$";
    assert!(
        fancy_regex::Regex::new(pattern)
            .unwrap()
            .is_match(&failing_line)
            .is_err(),
        "fixture must reach runtime regex failure"
    );

    for fail_stderr in [false, true] {
        assert_grep_eval_case(pattern, &failing_line, fail_stderr).await;
    }
}

#[cfg(test)]
mod source_ceiling;

mod selected_integrity;
