use super::*;

#[tokio::test]
async fn strict_selected_integrity_file_positional_windows_keep_style_coordinates_and_terminators()
{
    let dir = TestDir::new();
    let path = write_fixture(
        &dir,
        "invalid.txt",
        "α\r\n"
            .as_bytes()
            .iter()
            .copied()
            .chain([0xff, b'\n'])
            .chain("ω".bytes())
            .collect::<Vec<_>>(),
    );
    let server = make_server(dir.path());
    for style in [ResultStyle::Model, ResultStyle::Script] {
        for (window, model, script, start, end) in [
            (json!({"limit":1}), "α", "α\r\n", 1, 1),
            (json!({"offset":3}), "ω", "ω", 3, 3),
            (json!({"offset":2,"tail":1}), "ω", "ω", 3, 3),
            (
                json!({"head_lines":1,"tail_lines":1}),
                "α\nω",
                "α\r\nω",
                1,
                3,
            ),
            (json!({"head_lines":0}), "", "", 0, 0),
            (json!({"tail_lines":0}), "", "", 0, 0),
            (
                json!({"offset":3,"line_numbers":true}),
                "3: ω",
                "3: ω",
                3,
                3,
            ),
        ] {
            let mut args =
                json!({"on_overflow":"error","line_numbers":false,"max_output_bytes":4096});
            args.as_object_mut()
                .unwrap()
                .extend(window.as_object().unwrap().clone());
            let result = read(&server, &path, args, style).await;
            let text = selected_text(&result, style);
            if style == ResultStyle::Script {
                assert_eq!(text, script, "{result:?}");
                let fields = result.structured_content.unwrap();
                assert_eq!(fields["total_lines"], 3);
                assert_eq!(fields["start_line"], start);
                assert_eq!(fields["end_line"], end);
            } else {
                assert_eq!(text.split("\n\n[").next().unwrap(), model, "{result:?}");
            }
        }
    }
}

#[tokio::test]
async fn strict_selected_integrity_file_rejects_selected_malformed_and_grep_ambiguity() {
    let dir = TestDir::new();
    let path = write_fixture(&dir, "invalid.txt", b"valid\n\xc3\n\xa9\nend");
    let server = make_server(dir.path());
    for style in [ResultStyle::Model, ResultStyle::Script] {
        for window in [
            json!({}),
            json!({"offset":2,"limit":1}),
            json!({"offset":3,"limit":1}),
            json!({"head_lines":2}),
            json!({"tail":2}),
            json!({"grep":"valid","head_lines":1}),
            json!({"grep":"absent","head_lines":0}),
        ] {
            let mut args =
                json!({"on_overflow":"error","line_numbers":false,"max_output_bytes":4096});
            args.as_object_mut()
                .unwrap()
                .extend(window.as_object().unwrap().clone());
            let result = read(&server, &path, args, style).await;
            assert_eq!(result.is_error, Some(true), "{style:?}: {result:?}");
            assert!(
                text_content(&result).contains("file is not valid UTF-8"),
                "{result:?}"
            );
            assert!(result.structured_content.is_none());
        }
    }
}

#[tokio::test]
async fn strict_selected_integrity_file_keeps_zero_offset_tail_limit_and_selected_budget_errors() {
    let dir = TestDir::new();
    let path = write_fixture(&dir, "invalid.txt", b"valid\n\xff\nend");
    let server = make_server(dir.path());
    for style in [ResultStyle::Model, ResultStyle::Script] {
        for (window, expected) in [
            (json!({"offset":0}), "offset must be >= 1"),
            (json!({"offset":4}), "beyond end of result set"),
            (json!({"tail":0}), "tail must be at least 1"),
            (json!({"limit":0}), "limit must be at least 1"),
        ] {
            let mut args = json!({"path":path_string(&path),"on_overflow":"error"});
            args.as_object_mut()
                .unwrap()
                .extend(window.as_object().unwrap().clone());
            let error = server
                .read_file_impl(serde_json::from_value(args).unwrap(), style)
                .await
                .unwrap_err();
            assert!(error.message.contains(expected), "{error:?}");
        }
        let over = read(
            &server,
            &path,
            json!({"on_overflow":"error","head_lines":1,"max_output_bytes":1}),
            style,
        )
        .await;
        assert_eq!(over.is_error, Some(true));
        assert!(
            text_content(&over).contains("selected file content requires"),
            "{over:?}"
        );
    }
}

#[tokio::test]
async fn strict_selected_integrity_empty_file_still_validates_grep_in_both_styles() {
    let dir = TestDir::new();
    let path = write_fixture(&dir, "empty.txt", "");
    let server = make_server(dir.path());
    for style in [ResultStyle::Model, ResultStyle::Script] {
        let params = serde_json::from_value(
            json!({"path":path_string(&path),"on_overflow":"error","grep":"[","head_lines":0}),
        )
        .unwrap();
        let error = server.read_file_impl(params, style).await.unwrap_err();
        assert!(error.message.contains("invalid grep regex:"), "{error:?}");
        for grep in [None, Some("absent")] {
            let result = read(
                &server,
                &path,
                json!({"on_overflow":"error","grep":grep,"head_lines":0}),
                style,
            )
            .await;
            assert_ne!(result.is_error, Some(true), "{result:?}");
            assert!(
                text_content(&result).contains("empty file, 0 lines"),
                "{result:?}"
            );
        }
    }
}
