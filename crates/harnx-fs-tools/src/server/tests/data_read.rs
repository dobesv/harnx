use super::structural_read::read;
use super::*;

#[tokio::test]
async fn data_outline_pages_paths_and_selected_byte_continuation() {
    let dir = TestDir::new();
    let server = make_server(dir.path());
    for (name, source, selector, expected) in [
        (
            "config.json",
            "{\"a/b\": {\"long\": \"éééééééééé\"}, \"other\": []}",
            "/a~1b",
            "\"a/b\": {\"long\": \"éééééééééé\"}",
        ),
        (
            "config.yml",
            "---\na/b:\n  long: éééééééééé\nother: []\n",
            "/0/a~1b",
            "a/b:\n  long: éééééééééé\n",
        ),
    ] {
        let path = write_fixture(&dir, name, source);
        let first = read(&server, &path, json!({"view":"outline", "limit":2}))
            .await
            .structured_content
            .unwrap();
        assert_eq!(first["parse_complete"], true);
        assert_eq!(first["cache_hit"], false);
        assert!(first["next_offset"].is_number());
        let mut combined = String::new();
        let mut offset = 0;
        let selected = read(&server, &path, json!({"select":selector}))
            .await
            .structured_content
            .unwrap();
        let id = selected["selected_id"].as_str().unwrap();
        loop {
            let page = read(
                &server,
                &path,
                json!({"select":id, "byte_offset":offset, "max_output_bytes":9}),
            )
            .await
            .structured_content
            .unwrap();
            combined.push_str(page["text"].as_str().unwrap());
            let Some(next) = page["next_byte_offset"].as_u64() else {
                break;
            };
            assert!(next > offset);
            offset = next;
        }
        assert_eq!(combined, expected);
        let numbered = server
            .read_file_impl(
                serde_json::from_value(
                    json!({"path":path, "select":selector, "line_numbers":true}),
                )
                .unwrap(),
                ResultStyle::Model,
            )
            .await
            .unwrap();
        assert!(numbered.structured_content.is_none());
        assert!(text_content(&numbered).contains(if name.ends_with("json") {
            "1: \"a/b\""
        } else {
            "2: a/b:"
        }));
        std::fs::write(&path, "{}").unwrap();
        assert!(text_content(&read(&server, &path, json!({"select":id})).await).contains("Stale"));
    }
}

#[tokio::test]
async fn data_partial_indexes_ambiguity_and_authorization() {
    let dir = TestDir::new();
    let server = make_server(dir.path());
    for (name, source, selector) in [
        ("invalid.json", "{\"key\": 1.}", "/key"),
        (
            "complex.yaml",
            "? [a, b]\n: complex\nvalid: 1\n",
            "/0/valid",
        ),
    ] {
        let path = write_fixture(&dir, name, source);
        let fields = read(&server, &path, json!({"view":"outline"}))
            .await
            .structured_content
            .unwrap();
        assert_eq!(fields["parse_complete"], false);
        assert!(
            text_content(&read(&server, &path, json!({"select":selector})).await)
                .contains("complete syntax index")
        );
    }
    let path = write_fixture(&dir, "duplicates.json", "{\"key\":1, \"key\":2}");
    assert!(
        text_content(&read(&server, &path, json!({"select":"/key"})).await).contains("Ambiguous")
    );
    let denied = FsServer::new(ResolvedAllowlist::new());
    let error = denied
        .read_file_impl(
            serde_json::from_value(json!({"path":path, "view":"outline"})).unwrap(),
            ResultStyle::Script,
        )
        .await
        .unwrap_err();
    assert!(error.message.contains("denied"));
}
