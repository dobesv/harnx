use super::*;

#[tokio::test]
async fn randomized_maps_keep_ids_and_source_continuations_deterministic() {
    let entry = SessionLogEntry::DataUrls {
        urls: (0..40)
            .map(|i| (format!("key{i}"), format!("cid:{}", "x".repeat(80))))
            .collect(),
    };
    let wire = serde_json::to_value(&entry).unwrap();
    let id = discovered_id(std::slice::from_ref(&entry), None).await;
    let canonical = serde_yaml::to_string(&canonical_projection(&entry).unwrap()).unwrap();
    let mut args = json!({"select":id,"max_output_bytes":1024});
    let mut text = String::new();
    loop {
        let fresh: SessionLogEntry = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(discovered_id(std::slice::from_ref(&fresh), None).await, id);
        let page = render(&[fresh], args, "own", true).await.unwrap();
        text.push_str(page["text"].as_str().unwrap());
        if page["complete"] == true {
            break;
        }
        assert!(!page["text"].as_str().unwrap().is_empty());
        args = page["continuation"].clone();
    }
    assert_eq!(text, canonical);
}

#[tokio::test]
async fn empty_prose_is_not_advertised_and_section_eof_returns_complete_empty_text() {
    let empty = SessionLogEntry::ToolCalls {
        text: String::new(),
        thought: None,
        calls: Vec::new(),
        timestamp: None,
        fence_token: None,
    };
    let outline = render(&[empty], json!({"view":"outline"}), "own", false)
        .await
        .unwrap();
    assert_eq!(outline["events"][0]["content_pointers"], json!([]));
    let entries = vec![message("{\"target\":42}")];
    let id = discovered_id(&entries, None).await;
    let page = render(&entries,json!({"select":id,"content_pointer":"/content","section":"/target","byte_offset":"\"target\":42".len(),"max_output_bytes":1024}),"own",true).await.unwrap();
    assert_eq!(page["text"], "");
    assert_eq!(page["complete"], true);
    assert_eq!(page["continuation"], Value::Null);
    assert!(
        crate::tool::session_json_output(page, true)
            .value
            .to_string()
            .len()
            <= 1024
    );
}

#[test]
fn noncanonical_ids_and_invalid_pointer_escapes_fail_before_storage_reads() {
    let id = format!("h1:1:{}", "A".repeat(32));
    assert!(HistoryRead::parse(json!({"select":id})).is_err());
    let id = format!("h1:1:{}", "a".repeat(32));
    for pointer in ["/content/~2", "/content/~", "content"] {
        assert!(HistoryRead::parse(json!({"select":id,"content_pointer":pointer})).is_err());
    }
}

/// An embedded outline row too big for the clamped 4 KiB budget gets the
/// clamp's advice (narrow the read), not "increase the byte budget".
#[tokio::test]
async fn an_outline_row_over_the_clamp_says_to_narrow_the_read() {
    // JSON escapes each U+0001 as six bytes, so this key's row is ~6 KB.
    let key = "\u{1}".repeat(1_000);
    let entries = vec![message(&json!({ key: 1, "small": 2 }).to_string())];
    let past = Some(crate::session_history::budget::ContextHeadroom {
        threshold_tokens: 150_000,
        used_tokens: 400_000,
    });
    let id = discovered_id(&entries, None).await;
    for structured in [false, true] {
        let args = json!({"view":"outline","select":id,"content_pointer":"/content","offset":2});
        let mut request = HistoryRead::parse(args).unwrap();
        request.limit_to_headroom(past);
        let loaded = vec![(1, entries[0].clone())];
        let window = match request.resolved().mode {
            ReadMode::Sequential(_) => LoadedWindow::Sequential {
                entries: loaded,
                capped: false,
                scanned_through: Some(1),
            },
            ReadMode::Continuation { .. } => LoadedWindow::Continuation { entries: loaded },
        };
        let error = request.render(window, "own", structured).await.unwrap_err();
        assert!(error.contains("compaction threshold"), "{error}");
        assert!(!error.contains("increase the byte budget"), "{error}");
    }
}
