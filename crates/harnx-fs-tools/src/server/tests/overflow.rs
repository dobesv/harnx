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
