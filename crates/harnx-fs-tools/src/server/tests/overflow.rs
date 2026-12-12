use super::*;

async fn read(
    server: &FsServer,
    path: &Path,
    mut args: Value,
    style: ResultStyle,
) -> CallToolResult {
    args["path"] = json!(path_string(path));
    server
        .read_file_impl(serde_json::from_value(args).unwrap(), style)
        .await
        .unwrap()
}

#[tokio::test]
async fn automatic_overflow_is_bounded_and_recovers_original_source() {
    let dir = TestDir::new();
    let source=json!({"first":"x".repeat(20_000),"target":{"secret":"original"},"last":"y".repeat(20_000)}).to_string();
    let path = write_fixture(&dir, "wide.json", &source);
    let server = make_server(dir.path());
    let result = read(
        &server,
        &path,
        json!({"max_output_bytes":4096}),
        ResultStyle::Model,
    )
    .await;
    let text = text_content(&result);
    assert!(text.contains("table of contents"), "{text}");
    assert!(text.contains("/target"), "{text}");
    assert!(serde_json::to_vec(&result).unwrap().len() <= 4096);
    let selected = read(
        &server,
        &path,
        json!({"select":"/target","line_numbers":false}),
        ResultStyle::Script,
    )
    .await;
    assert_eq!(
        selected.structured_content.unwrap()["text"],
        "\"target\":{\"secret\":\"original\"}"
    );
    let below = read(
        &server,
        &path,
        json!({"max_output_bytes":65536}),
        ResultStyle::Model,
    )
    .await;
    assert!(!text_content(&below).contains("table of contents"));
}

#[tokio::test]
async fn explicit_policies_scripts_and_unknown_formats_keep_content() {
    let dir = TestDir::new();
    let path = write_fixture(
        &dir,
        "input.txt",
        json!({"data":"x".repeat(20_000)}).to_string(),
    );
    let server = make_server(dir.path());
    for args in [
        json!({"on_overflow":"head_tail"}),
        json!({"head_lines":1}),
        json!({"offset":1}),
        json!({"limit":1}),
        json!({"tail_lines":0}),
        json!({"grep":"data"}),
    ] {
        let mut args = args;
        args["max_output_bytes"] = 4096.into();
        assert!(
            !text_content(&read(&server, &path, args, ResultStyle::Model).await)
                .contains("table of contents")
        );
    }
    let raw = read(
        &server,
        &path,
        json!({"max_output_bytes":4096}),
        ResultStyle::Script,
    )
    .await;
    assert!(!text_content(&raw).contains("table of contents"));
    let hinted = read(
        &server,
        &path,
        json!({"max_output_bytes":4096,"language":"json"}),
        ResultStyle::Model,
    )
    .await;
    assert!(text_content(&hinted).contains("table of contents"));
    let small = read(
        &server,
        &path,
        json!({"max_output_bytes":30}),
        ResultStyle::Model,
    )
    .await;
    assert!(!text_content(&small).contains("table of contents"));
    let plain = write_fixture(&dir, "log.txt", "ordinary output\n".repeat(600));
    assert!(!text_content(
        &read(
            &server,
            &plain,
            json!({"max_output_bytes":4096}),
            ResultStyle::Model
        )
        .await
    )
    .contains("table of contents"));
    let invalid=server.read_file_impl(serde_json::from_value(json!({"path":path_string(&dir.path().join("missing.json")),"on_overflow":"outline","head_lines":1})).unwrap(),ResultStyle::Model).await.unwrap_err();
    assert!(invalid.message.contains("cannot combine"));
}

mod evaluation;
mod strict;

#[tokio::test]
async fn outline_recovery_keeps_unusual_file_names_exact() {
    let dir = TestDir::new();
    let path = write_fixture(
        &dir,
        "a\u{fffd}\u{85}.json",
        json!({"data":"x".repeat(20_000),"target":42}).to_string(),
    );
    let server = make_server(dir.path());
    let result = read(
        &server,
        &path,
        json!({"max_output_bytes":4096}),
        ResultStyle::Model,
    )
    .await;
    let text = text_content(&result);
    let args = text
        .split("Read original source with this read tool ")
        .nth(1)
        .unwrap()
        .lines()
        .next()
        .unwrap()
        .strip_suffix('.')
        .unwrap();
    let mut args: Value = serde_json::from_str(args).unwrap();
    assert_eq!(args["path"], path_string(&path));
    args["select"] = "/target".into();
    args["line_numbers"] = false.into();
    let result = server
        .read_file_impl(serde_json::from_value(args).unwrap(), ResultStyle::Model)
        .await
        .unwrap();
    assert!(text_content(&result).contains("\"target\":42"));
}

#[tokio::test]
async fn error_mode_is_complete_or_error_after_intentional_selection() {
    let dir = TestDir::new();
    let path = write_fixture(&dir, "strict.txt", "abc\ndef\nghi\n");
    let server = make_server(dir.path());
    for style in [ResultStyle::Model, ResultStyle::Script] {
        let cap = if style == ResultStyle::Model { 3 } else { 4 };
        let args = json!({"on_overflow":"error","offset":2,"limit":1,"line_numbers":false,"max_output_bytes":cap});
        let fit = read(&server, &path, args.clone(), style).await;
        assert_ne!(fit.is_error, Some(true), "{fit:?}");
        let mut args = args;
        args["max_output_bytes"] = (cap - 1).into();
        let fail = read(&server, &path, args, style).await;
        assert_eq!(fail.is_error, Some(true), "{fail:?}");
        assert!(text_content(&fail).contains("effective budget="));
        let selected = read(&server, &path, json!({"on_overflow":"error","head_lines":1,"tail_lines":0,"max_output_bytes":4,"line_numbers":false}), style).await;
        assert_ne!(selected.is_error, Some(true), "{selected:?}");
        let empty = read(
            &server,
            &path,
            json!({"on_overflow":"error","head_lines":0,"tail_lines":0,"max_output_bytes":1}),
            style,
        )
        .await;
        assert_ne!(empty.is_error, Some(true), "{empty:?}");
    }
    let numbered = read(
        &server,
        &path,
        json!({"on_overflow":"error","limit":1,"max_output_bytes":3}),
        ResultStyle::Model,
    )
    .await;
    assert_eq!(numbered.is_error, Some(true), "{numbered:?}");
    let long = write_fixture(&dir, "many.txt", "x\n".repeat(2200));
    let full = read(
        &server,
        &long,
        json!({"on_overflow":"error","line_numbers":false,"max_output_bytes":10000}),
        ResultStyle::Script,
    )
    .await;
    assert_ne!(full.is_error, Some(true), "{full:?}");
    assert_eq!(
        full.structured_content.unwrap()["text"]
            .as_str()
            .unwrap()
            .lines()
            .count(),
        2200
    );
}

#[tokio::test]
async fn error_mode_structural_selection_never_returns_budget_preview() {
    let dir = TestDir::new();
    let path = write_fixture(
        &dir,
        "strict.json",
        "{\"target\":\"abcdefgh\",\"other\":42}",
    );
    let server = make_server(dir.path());
    for style in [ResultStyle::Model, ResultStyle::Script] {
        let fail = read(
            &server,
            &path,
            json!({"on_overflow":"error","select":"/target","max_output_bytes":4}),
            style,
        )
        .await;
        assert_eq!(fail.is_error, Some(true), "{fail:?}");
        let fit = read(
            &server,
            &path,
            json!({"on_overflow":"error","select":"/target","max_output_bytes":1000}),
            style,
        )
        .await;
        assert_ne!(fit.is_error, Some(true), "{fit:?}");
        let outline = read(
            &server,
            &path,
            json!({"on_overflow":"error","view":"outline","max_output_bytes":1}),
            style,
        )
        .await;
        assert_eq!(outline.is_error, Some(true), "{outline:?}");
    }
}

#[test]
fn strict_error_is_advertised_in_filesystem_read_schema() {
    let schema = serde_json::to_value(rmcp::schemars::schema_for!(ReadFileParams)).unwrap();
    assert!(
        schema["properties"]["on_overflow"]["enum"]
            .as_array()
            .unwrap()
            .contains(&json!("error")),
        "{schema}"
    );
}

#[tokio::test]
async fn error_mode_refuses_automatic_outline_instead_of_selected_source() {
    let dir = TestDir::new();
    let source = json!({"data": "x".repeat(20_000), "target": 42}).to_string();
    let path = write_fixture(&dir, "strict-auto.json", &source);
    let server = make_server(dir.path());
    let cap = 4096;
    assert!(source.len() > cap);
    let preview = read(
        &server,
        &path,
        json!({"max_output_bytes":cap}),
        ResultStyle::Model,
    )
    .await;
    assert_ne!(preview.is_error, Some(true), "{preview:?}");
    assert!(
        text_content(&preview).contains("table of contents"),
        "{preview:?}"
    );
    assert!(serde_json::to_vec(&preview).unwrap().len() <= cap);
    let strict = read(
        &server,
        &path,
        json!({"on_overflow":"error","max_output_bytes":cap}),
        ResultStyle::Model,
    )
    .await;
    assert_eq!(strict.is_error, Some(true), "{strict:?}");
    assert!(
        text_content(&strict).contains("selected file content requires"),
        "{strict:?}"
    );
}

#[tokio::test]
async fn error_mode_checks_serialized_image_envelope() {
    use base64::Engine as _;
    let dir = TestDir::new();
    let png = base64::engine::general_purpose::STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=").unwrap();
    let path = write_fixture(&dir, "strict.png", &png);
    let server = make_server(dir.path());
    let full = read(
        &server,
        &path,
        json!({"on_overflow":"error"}),
        ResultStyle::Model,
    )
    .await;
    assert_ne!(full.is_error, Some(true), "{full:?}");
    assert_eq!(
        serde_json::to_value(&full).unwrap()["content"][0]["type"],
        "image"
    );
    let cap = serde_json::to_vec(&full).unwrap().len();
    assert!(cap > png.len());
    let fit = read(
        &server,
        &path,
        json!({"on_overflow":"error","max_output_bytes":cap}),
        ResultStyle::Model,
    )
    .await;
    assert_ne!(fit.is_error, Some(true), "{fit:?}");
    let fail = read(
        &server,
        &path,
        json!({"on_overflow":"error","max_output_bytes":cap - 1}),
        ResultStyle::Model,
    )
    .await;
    assert_eq!(fail.is_error, Some(true), "{fail:?}");
    assert!(
        text_content(&fail).contains("image response exceeds byte budget"),
        "{fail:?}"
    );
}

#[tokio::test]
async fn error_mode_windows_keep_text_bounds_and_omission_notes_together() {
    let dir = TestDir::new();
    let path = write_fixture(&dir, "strict-window.txt", "one\ntwo\nthree\nfour\nfive\n");
    let server = make_server(dir.path());
    for (head, tail, expected, start, end, omitted) in [
        (1, 0, "two\n", 2, 2, 2),
        (0, 1, "four\n", 4, 4, 2),
        (1, 1, "two\nfour\n", 2, 4, 1),
        (0, 0, "", 0, 0, 3),
    ] {
        let args = json!({"on_overflow":"error","offset":2,"limit":3,"head_lines":head,"tail_lines":tail,"line_numbers":false,"max_output_bytes":expected.len()});
        let script = read(&server, &path, args.clone(), ResultStyle::Script).await;
        assert_ne!(script.is_error, Some(true), "{script:?}");
        let fields = script.structured_content.unwrap();
        assert_eq!(fields["text"], expected);
        assert_eq!(fields["start_line"], start);
        assert_eq!(fields["end_line"], end);
        assert_eq!(fields["total_lines"], 5);
        assert!(
            fields["notes"]
                .as_array()
                .unwrap()
                .contains(&json!(format!("{omitted} lines left out"))),
            "{fields}"
        );
        let model = read(&server, &path, args, ResultStyle::Model).await;
        assert_ne!(model.is_error, Some(true), "{model:?}");
        assert!(
            text_content(&model).starts_with(expected.trim_end_matches('\n')),
            "{model:?}"
        );
        assert!(
            text_content(&model).contains(&format!("{omitted} lines left out")),
            "{model:?}"
        );
        let summary = serde_json::to_value(&model).unwrap()["content"][1]["text"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(
            summary.contains(&format!("lines {start}–{end} of 5")),
            "{summary}"
        );
    }
}
