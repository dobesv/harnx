use super::*;

#[tokio::test]
async fn yaml_code_and_malformed_documents_use_shared_navigation_contracts() {
    for (source, language, section, expected) in [
        (
            "---\na: &a\n  target: 42 # retain comment\nb: *a\n---\nc: second\n",
            "yaml",
            "/0/a/target",
            "target: 42",
        ),
        (
            "fn target() { println!(\"exact\"); }\n",
            "rust",
            "target",
            "println!",
        ),
        (
            "def target():\n    return 42\n",
            "python",
            "target",
            "return 42",
        ),
        (
            "function target() { return 42; }\n",
            "typescript",
            "target",
            "return 42",
        ),
    ] {
        let entries = vec![message(source)];
        let id = discovered_id(&entries, None).await;
        let outline = render(
            &entries,
            json!({"view":"outline","select":id,"content_pointer":"/content","language":language}),
            "own",
            false,
        )
        .await
        .unwrap();
        assert_eq!(outline["outline"]["parse_complete"], true);
        let selected = render(
            &entries,
            json!({"select":id,"content_pointer":"/content","language":language,"section":section}),
            "own",
            false,
        )
        .await
        .unwrap();
        assert!(selected["text"].as_str().unwrap().contains(expected));
        assert!(source.contains(selected["text"].as_str().unwrap()));
    }
    let entries = vec![message("{\"a\":1,")];
    let id = discovered_id(&entries, None).await;
    let outline = render(
        &entries,
        json!({"view":"outline","select":id,"content_pointer":"/content","language":"json"}),
        "own",
        false,
    )
    .await
    .unwrap();
    assert_eq!(outline["outline"]["parse_complete"], false);
    assert!(render(
        &entries,
        json!({"select":id,"content_pointer":"/content","language":"json","section":"/a"}),
        "own",
        false
    )
    .await
    .is_err());
}

#[tokio::test]
async fn plain_text_remains_readable_and_missing_or_invalid_source_requests_fail() {
    let entries = vec![message("plain é output")];
    let first = render(
        &entries,
        json!({"view":"outline","entry_index":1}),
        "own",
        false,
    )
    .await
    .unwrap();
    let id = first["events"][0]["id"].clone();
    let page = render(
        &entries,
        json!({"select":id,"content_pointer":"/content"}),
        "own",
        true,
    )
    .await
    .unwrap();
    assert_eq!(page["text"], "plain é output");
    for args in [
        json!({"view":"outline","select":id,"content_pointer":"/content"}),
        json!({"select":id,"content_pointer":"/missing"}),
        json!({"select":id,"content_pointer":"/content","byte_offset":7}),
        json!({"select":id,"content_pointer":"/content","byte_offset":1000}),
    ] {
        assert!(render(&entries, args, "own", false).await.is_err());
    }
    let old = json!({"view":"outline","select":id,"content_pointer":"/content","language":"json"});
    assert!(render(&[], old, "own", false)
        .await
        .unwrap_err()
        .contains("not present"));
}
