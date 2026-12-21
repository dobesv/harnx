use super::*;

#[tokio::test]
async fn chronological_paging_covers_every_match_and_advances_empty_capped_scans() {
    let entries: Vec<_> = (0..30).map(|i| message(&format!("prompt {i}"))).collect();
    for structured in [false, true] {
        let mut start = 1;
        let mut seen = Vec::new();
        loop {
            let page = render(&entries,json!({"view":"outline","index_min":start,"index_max":20,"max_output_bytes":1024,"limit":3}),"own",structured).await.unwrap();
            assert!(
                crate::tool::session_json_output(page.clone(), structured)
                    .value
                    .to_string()
                    .len()
                    <= 1024
            );
            let rows = page["events"].as_array().unwrap();
            assert!(!rows.is_empty());
            seen.extend(rows.iter().map(|row| row["index"].as_u64().unwrap()));
            if page["next_index"].is_null() {
                break;
            }
            let next = page["next_index"].as_u64().unwrap();
            assert!(next > start);
            start = next;
        }
        assert_eq!(seen, (1..=20).collect::<Vec<_>>());
    }
    let request = HistoryRead::parse(json!({"view":"outline","text_regex":"missing"})).unwrap();
    let window = LoadedWindow::Sequential {
        entries: vec![(100, message("different"))],
        capped: true,
        scanned_through: Some(150),
    };
    let page = request.render(window, "own", false).await.unwrap();
    assert_eq!(page["events"], json!([]));
    assert_eq!(page["next_index"], 151);
    assert_eq!(page["scanned_through"], 150);
}

#[tokio::test]
async fn embedded_outline_continuations_and_depth_expansion_keep_whole_rows() {
    let data: serde_json::Map<String, Value> = (0..60)
        .map(|i| {
            (
                format!("key{i:03}"),
                json!({"deep":{"deeper":{"target":i}}}),
            )
        })
        .collect();
    let entries = vec![message(&Value::Object(data).to_string())];
    let id = discovered_id(&entries, None).await;
    for structured in [false, true] {
        let mut args = json!({"view":"outline","select":id,"content_pointer":"/content","max_depth":2,"limit":7,"max_output_bytes":4096});
        let mut ids = std::collections::HashSet::new();
        loop {
            let page = render(&entries, args, "own", structured).await.unwrap();
            assert!(
                crate::tool::session_json_output(page.clone(), structured)
                    .value
                    .to_string()
                    .len()
                    <= 4096
            );
            for row in page["outline"]["entries"].as_array().unwrap() {
                assert!(ids.insert(row["id"].as_str().unwrap().to_owned()));
            }
            if page["continuation"].is_null() {
                break;
            }
            assert_eq!(page["continuation"]["limit"], 7);
            args = page["continuation"].clone();
        }
        assert_eq!(ids.len(), 61);
    }
    let deep = vec![message("# Top\nbody\n##### Deep\noriginal\n")];
    let first = render(&deep, json!({"view":"outline"}), "own", false)
        .await
        .unwrap();
    let outline = render(&deep,json!({"view":"outline","select":first["events"][0]["id"],"content_pointer":"/content","language":"markdown"}),"own",false).await.unwrap();
    assert_eq!(outline["expansion"]["max_depth"], 5);
    let expanded = render(&deep, outline["expansion"].clone(), "own", false)
        .await
        .unwrap();
    assert_eq!(expanded["outline"]["entries"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn navigation_measures_bytes_and_calls_against_legacy_recovery() {
    let source =
        json!({"padding":"x".repeat(60000),"target":{"answer":42},"tail":"z".repeat(60000)})
            .to_string();
    let entries = vec![
        message(&source),
        SessionLogEntry::Compress {
            prompt: "summary omits result detail".into(),
        },
    ];
    let first = render(
        &entries,
        json!({"view":"outline","max_output_bytes":4096}),
        "own",
        false,
    )
    .await
    .unwrap();
    let id = first["events"][0]["id"].clone();
    let outline = render(
        &entries,
        json!({"view":"outline","select":id,"content_pointer":"/content","max_output_bytes":4096}),
        "own",
        false,
    )
    .await
    .unwrap();
    let selected = render(&entries,json!({"select":id,"content_pointer":"/content","section":"/target","max_output_bytes":4096}),"own",false).await.unwrap();
    let nav_bytes: usize = [&first, &outline, &selected]
        .into_iter()
        .map(|p| {
            crate::tool::session_json_output(p.clone(), false)
                .value
                .to_string()
                .len()
        })
        .sum();
    let mut offset = 0;
    let mut legacy_bytes = 0;
    let mut calls = 0;
    loop {
        let request = HistoryRead::parse(
            json!({"entry_index":1,"byte_offset":offset,"max_output_bytes":4096}),
        )
        .unwrap();
        let page = request
            .page(
                LoadedWindow::Continuation {
                    entries: vec![(1, entries[0].clone())],
                },
                false,
            )
            .unwrap();
        legacy_bytes += crate::tool::session_json_output(page.clone(), false)
            .value
            .to_string()
            .len();
        calls += 1;
        if page["text"].as_str().unwrap().contains("answer: 42")
            || page["text"].as_str().unwrap().contains("answer\":42")
        {
            break;
        }
        if page["continuation"].is_null() {
            break;
        }
        offset = page["continuation"]["byte_offset"].as_u64().unwrap();
    }
    println!("history lookup: navigation 3 calls/{nav_bytes} bytes; legacy {calls} calls/{legacy_bytes} bytes");
    assert_eq!(selected["text"], "\"target\":{\"answer\":42}");
    assert!(nav_bytes < legacy_bytes);
    assert!(calls > 3);
}

/// Selected content followed through its continuations while the session is
/// past its compaction threshold: every response fits the 4 KiB floor and
/// says so, each step advances, and the continuations repeat the caller's
/// own max_output_bytes rather than the clamped value.
#[tokio::test]
async fn selected_content_makes_progress_under_the_4_kib_clamp() {
    let source = "\"\\\u{1}\né漢😀\t<>".repeat(3_000);
    let entries = vec![message(&source)];
    let past = Some(crate::session_history::budget::ContextHeadroom {
        threshold_tokens: 150_000,
        used_tokens: 400_000,
    });
    let id = discovered_id(&entries, None).await;
    for structured in [false, true] {
        let mut args = json!({"select":id,"content_pointer":"/content","max_output_bytes":65_536});
        let mut rebuilt = String::new();
        let mut calls = 0;
        loop {
            let mut request = HistoryRead::parse(args.clone()).unwrap();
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
            let page = request.render(window, "own", structured).await.unwrap();
            let size = crate::session_history::budget::response_len(&page, structured);
            assert!(size <= 4_096, "{size}");
            assert_eq!(
                page["budget"],
                json!({"requested":65_536,"applied":4_096,"reason":"context_headroom"})
            );
            let text = page["text"].as_str().unwrap();
            assert!(!text.is_empty());
            rebuilt.push_str(text);
            calls += 1;
            assert!(calls < 1_000);
            if page["continuation"].is_null() {
                break;
            }
            assert_eq!(page["continuation"]["max_output_bytes"], 65_536);
            assert!(
                page["continuation"]["byte_offset"].as_u64().unwrap()
                    > page["byte_offset"].as_u64().unwrap()
            );
            args = page["continuation"].clone();
        }
        assert_eq!(rebuilt, source);
    }
}

#[tokio::test]
async fn clamped_navigation_too_small_suggests_only_navigation_arguments() {
    // A pointer this long can't fit its own metadata in the 4 KiB a read
    // past the compaction threshold gets.
    let key = "k".repeat(5_000);
    let entry = SessionLogEntry::ToolResults {
        handoff_selection: None,
        results: vec![ToolOutput {
            id: Some("a".into()),
            name: "fetch".into(),
            output: json!({ key.clone(): "value" }),
            markdown: None,
            content: Vec::new(),
            user_surfaces: Vec::new(),
            switch_agent: None,
            coalesce_key: None,
        }],
        timestamp: None,
    };
    let entries = vec![entry];
    let past = Some(crate::session_history::budget::ContextHeadroom {
        threshold_tokens: 150_000,
        used_tokens: 400_000,
    });
    let id = discovered_id(&entries, None).await;
    for structured in [false, true] {
        let args = json!({"select": id, "content_pointer": format!("/results/0/output/{key}")});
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
        assert!(error.contains("content_pointer"), "{error}");
        for rejected in ["text_regex", "head_lines", "tool_name"] {
            assert!(!error.contains(rejected), "{rejected}: {error}");
        }
    }
}
