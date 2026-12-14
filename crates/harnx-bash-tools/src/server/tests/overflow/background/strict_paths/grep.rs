use super::{call, finished, fixture, json, text, BashToolset, ToolInvokeError};

#[tokio::test]
async fn strict_background_grep_filters_and_accepts_zero_matches_in_both_styles() {
    let (dir, server) = fixture();
    std::fs::write(dir.path().join("stdout.txt"), "keep-one\nomit\nkeep-two\n").unwrap();
    std::fs::write(dir.path().join("stderr.txt"), "omit-error\nkeep-error\n").unwrap();
    let id = finished(
        &server,
        dir.path(),
        "cat stdout.txt; cat stderr.txt >&2; exit 7",
    )
    .await;
    let toolset = BashToolset::from_server(server);
    for (script, tool) in [
        (false, "wait"),
        (false, "status"),
        (true, "wait"),
        (true, "status"),
    ] {
        for (pattern, stdout, stderr) in [
            ("^keep", "keep-one\nkeep-two\n", "keep-error\n"),
            ("^missing$", "", ""),
        ] {
            let result = call(&toolset, tool, json!({"execution_id":id,"on_overflow":"error","max_output_bytes":8192,"grep":pattern,"diff":"none"}), script, false).await.unwrap();
            assert_ne!(result["isError"], true, "{tool} script={script}: {result}");
            if script {
                assert_eq!(result["structuredContent"]["stdout"], stdout);
                assert_eq!(result["structuredContent"]["stderr"], stderr);
                assert_eq!(result["structuredContent"]["exit_code"], 7);
            } else {
                let output = text(&result);
                assert!(!output.contains("omit"), "{output}");
                for (name, expected) in [("stdout", stdout), ("stderr", stderr)] {
                    let frame =
                        format!("<!-- start {name} -->\n```\n{expected}\n```\n<!-- end {name} -->");
                    assert!(
                        output.contains(&frame),
                        "expected exact {name} selection {expected:?}: {output}"
                    );
                }
                assert!(output.contains("exit_code: 7"), "{output}");
            }
        }
    }
}

#[tokio::test]
async fn strict_background_grep_rejects_compilation_and_evaluation_errors_in_both_styles() {
    let (dir, server) = fixture();
    let failing_line = format!("{}bc", "a".repeat(64));
    let pattern = r"^(a|aa)+(?=b)b$";
    assert!(
        fancy_regex::Regex::new(pattern)
            .unwrap()
            .is_match(&failing_line)
            .is_err(),
        "fixture must reach runtime regex failure"
    );
    std::fs::write(
        dir.path().join("stdout.txt"),
        format!("ab\n{failing_line}\n"),
    )
    .unwrap();
    let id = finished(&server, dir.path(), "cat stdout.txt; exit 7").await;
    let toolset = BashToolset::from_server(server);
    for (script, tool) in [
        (false, "wait"),
        (false, "status"),
        (true, "wait"),
        (true, "status"),
    ] {
        let invalid = call(
            &toolset,
            tool,
            json!({"execution_id":id,"on_overflow":"error","grep":"["}),
            script,
            false,
        )
        .await
        .unwrap_err();
        assert!(
            matches!(invalid, ToolInvokeError::Recoverable(_)),
            "{invalid:?}"
        );
        assert!(
            invalid.to_string().contains("invalid grep pattern"),
            "{invalid}"
        );
        let result = call(&toolset, tool, json!({"execution_id":id,"on_overflow":"error","max_output_bytes":8192,"grep":pattern,"diff":"none"}), script, false).await.unwrap();
        assert_eq!(result["isError"], true, "{tool} script={script}: {result}");
        let diagnostic = text(&result);
        for expected in [
            "grep evaluation failed",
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
}
