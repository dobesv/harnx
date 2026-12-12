use super::*;

fn selected_text(result: &CallToolResult, style: ResultStyle) -> String {
    assert_ne!(result.is_error, Some(true), "{result:?}");
    match style {
        ResultStyle::Model => text_content(result),
        ResultStyle::Script => result.structured_content.as_ref().unwrap()["text"]
            .as_str()
            .unwrap()
            .to_owned(),
    }
}

#[tokio::test]
async fn error_mode_omitted_windows_return_entire_large_file_in_both_styles() {
    let dir = TestDir::new();
    let source = (1..=2200).map(|n| format!("row {n}\n")).collect::<String>();
    let path = write_fixture(&dir, "many.txt", &source);
    let server = make_server(dir.path());
    for style in [ResultStyle::Model, ResultStyle::Script] {
        let result = read(
            &server,
            &path,
            json!({"on_overflow":"error","line_numbers":false,"max_output_bytes":65536}),
            style,
        )
        .await;
        let expected = if style == ResultStyle::Model {
            source.trim_end_matches('\n')
        } else {
            &source
        };
        assert_eq!(selected_text(&result, style), expected, "{style:?}");
    }
}

#[tokio::test]
async fn error_mode_rejects_invalid_utf8_ordinary_files_in_both_styles() {
    let dir = TestDir::new();
    let path = write_fixture(&dir, "invalid.txt", b"valid prefix\ninvalid: \xff\n");
    let server = make_server(dir.path());
    for style in [ResultStyle::Model, ResultStyle::Script] {
        let result = read(
            &server,
            &path,
            json!({"on_overflow":"error","line_numbers":false,"max_output_bytes":65536}),
            style,
        )
        .await;
        assert_eq!(result.is_error, Some(true), "{style:?}: {result:?}");
        assert!(text_content(&result).contains("file is not valid UTF-8"));
        assert!(result.structured_content.is_none());
    }
}

#[tokio::test]
async fn error_mode_grep_returns_matches_and_distinguishes_empty_files() {
    let dir = TestDir::new();
    let path = write_fixture(
        &dir,
        "sparse.txt",
        "skip\nkeep two\nskip\nkeep four\nskip\nkeep six\nskip\n",
    );
    let empty_path = write_fixture(&dir, "empty.txt", "");
    let server = make_server(dir.path());
    for style in [ResultStyle::Model, ResultStyle::Script] {
        let result = read(&server, &path, json!({"on_overflow":"error","grep":"^keep","line_numbers":false,"max_output_bytes":65536}), style).await;
        let expected = if style == ResultStyle::Model {
            "keep two\nkeep four\nkeep six"
        } else {
            "keep two\nkeep four\nkeep six\n"
        };
        assert_eq!(selected_text(&result, style), expected);
        let zero = read(
            &server,
            &path,
            json!({"on_overflow":"error","grep":"absent","max_output_bytes":65536}),
            style,
        )
        .await;
        assert_ne!(zero.is_error, Some(true), "{zero:?}");
        assert!(text_content(&zero).contains("No matching lines found"));
        for grep in [None, Some("^keep")] {
            let args = json!({"on_overflow":"error","grep":grep,"max_output_bytes":65536});
            let empty = read(&server, &empty_path, args.clone(), style).await;
            let ordinary = read(&server, &empty_path, json!({"grep":grep}), style).await;
            assert_ne!(empty.is_error, Some(true), "{empty:?}");
            assert_eq!(text_content(&empty), text_content(&ordinary));
            assert!(text_content(&empty).contains("empty file, 0 lines"));
            if style == ResultStyle::Script {
                assert_eq!(empty.structured_content.unwrap()["text"], "");
            }
        }
    }
}

#[tokio::test]
async fn error_mode_sparse_grep_keeps_source_coordinates_for_disjoint_windows() {
    let dir = TestDir::new();
    let path = write_fixture(
        &dir,
        "sparse.txt",
        "skip\nkeep two\nskip\nkeep four\nskip\nkeep six\nskip\n",
    );
    let server = make_server(dir.path());
    for style in [ResultStyle::Model, ResultStyle::Script] {
        let result = read(&server, &path, json!({"on_overflow":"error","grep":"^keep","head_lines":1,"tail_lines":1,"line_numbers":true,"max_output_bytes":65536}), style).await;
        let expected = if style == ResultStyle::Model {
            "2: keep two\n6: keep six\n\n[1 lines left out]"
        } else {
            "2: keep two\n6: keep six\n"
        };
        assert_eq!(selected_text(&result, style), expected);
        assert!(
            user_summary(&result).contains("lines 2–6 of 7"),
            "{result:?}"
        );
        if style == ResultStyle::Script {
            let fields = result.structured_content.unwrap();
            assert_eq!(fields["total_lines"], 7);
            assert_eq!(fields["start_line"], 2);
            assert_eq!(fields["end_line"], 6);
            assert!(fields["notes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|n| n.as_str().unwrap().contains("1 lines left out")));
        }
    }
}

#[tokio::test]
async fn error_mode_grep_rejects_compile_and_evaluation_errors_in_both_styles() {
    let dir = TestDir::new();
    // Include the lookahead literal so regex prefilters cannot skip the failing VM path.
    let source = format!("{}bc\n", "a".repeat(64));
    let path = write_fixture(&dir, "backtracking.txt", &source);
    let server = make_server(dir.path());
    let pattern = r"^(a|aa)+(?=b)b$";
    assert!(fancy_regex::Regex::new(pattern)
        .unwrap()
        .is_match(source.trim_end())
        .is_err());
    for style in [ResultStyle::Model, ResultStyle::Script] {
        for (grep, message) in [
            ("[", "invalid grep regex:"),
            (pattern, "grep evaluation failed:"),
        ] {
            let params = serde_json::from_value(json!({"path":path_string(&path),"on_overflow":"error","grep":grep,"max_output_bytes":65536})).unwrap();
            let error = server.read_file_impl(params, style).await.unwrap_err();
            assert!(error.message.contains(message), "{style:?}: {error:?}");
        }
    }
}

mod selected_integrity;
