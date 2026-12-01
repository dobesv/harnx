use super::*;
use crate::session_history::read::HistoryRead;

fn output(id: &str, value: Value) -> ToolOutput {
    ToolOutput {
        id: Some(id.into()),
        name: "fetch".into(),
        output: value,
        markdown: None,
        content: vec![],
        user_surfaces: vec![],
        switch_agent: None,
    }
}

fn entry(results: Vec<ToolOutput>) -> SessionLogEntry {
    SessionLogEntry::ToolResults {
        results,
        handoff_selection: None,
        timestamp: None,
    }
}

async fn run(entries: &[SessionLogEntry], args: Value, structured: bool) -> Value {
    let read = HistoryRead::parse(args).unwrap();
    let indexed: Vec<_> = entries
        .iter()
        .cloned()
        .enumerate()
        .map(|(i, e)| (i as u64 + 1, e))
        .collect();
    let window = match read.resolved().mode {
        ReadMode::Sequential(_) => LoadedWindow::Sequential {
            entries: indexed,
            capped: false,
            scanned_through: Some(entries.len() as u64),
        },
        ReadMode::Continuation { entry_index, .. } => LoadedWindow::Continuation {
            entries: indexed
                .into_iter()
                .filter(|(index, _)| *index == entry_index)
                .collect(),
        },
    };
    let page = read.render(window, "session", structured).await.unwrap();
    assert!(
        page["view"] != "result"
            || crate::tool::session_json_output(page.clone(), structured)
                .value
                .to_string()
                .len()
                <= read.resolved().max_output_bytes
    );
    page
}

fn text(page: &Value) -> String {
    page["events"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|e| e["lines"].as_array().unwrap())
        .map(|r| r["text"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn result_bodies_unwrap_only_explicit_text_and_pretty_print_other_values() {
    let entries = [entry(vec![
        output(
            "one",
            json!({"content":[{"type":"text","text":"a\r\n"},{"type":"image","data":"hidden"},{"type":"text","text":"b"}]}),
        ),
        output("two", json!({"z":1,"a":2})),
    ])];
    let page = run(
        &entries,
        json!({"view":"result","call_id":"one","offset":2}),
        false,
    )
    .await;
    assert_eq!(text(&page), "\nb");
    assert_eq!(page["events"][0]["encoding"], "joined_text_blocks");
    let page = run(&entries, json!({"view":"result","call_id":"two"}), false).await;
    assert_eq!(text(&page), "{\n  \"a\": 2,\n  \"z\": 1\n}");
    assert_eq!(page["events"][0]["encoding"], "serialized_json");
}

#[tokio::test]
async fn grep_context_merges_and_pages_original_lines_without_duplicates() {
    let entries = [entry(vec![output(
        "c",
        json!("zero\nneedle\nsecond needle\nthree\nfour\nlast needle\nend"),
    )])];
    let mut args = json!({"call_id":"c","grep":"needle","context":1,"limit":2,"index_max":1});
    let mut lines = Vec::new();
    for _ in 0..20 {
        let page = run(&entries, args, false).await;
        if let Some(rows) = page["events"][0]["lines"].as_array() {
            lines.extend(rows.iter().map(|r| r["line"].as_u64().unwrap()));
        }
        args = page["continuation"].clone();
        if args.is_null() {
            break;
        }
        assert_eq!(args["call_id"], "c");
    }
    assert_eq!(lines, vec![1, 2, 3, 4, 5, 6, 7]);
}

#[tokio::test]
async fn cross_result_search_preserves_grouped_call_ordinals() {
    let entries = [
        entry(vec![
            output("a", json!("needle a")),
            output("b", json!("no")),
            output("c", json!("needle c")),
        ]),
        entry(vec![output("d", json!("needle d"))]),
    ];
    let mut args = json!({"grep":"needle","index_max":2});
    let mut ids = Vec::new();
    for _ in 0..10 {
        let page = run(&entries, args, true).await;
        ids.extend(
            page["events"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r["call_id"].as_str().unwrap().to_string()),
        );
        args = page["continuation"].clone();
        if args.is_null() {
            break;
        }
    }
    assert_eq!(ids, vec!["a", "c", "d"]);
}

#[tokio::test]
async fn long_utf8_lines_recover_exactly_under_both_envelope_budgets() {
    let source = format!("prefix {}\nlast\n", "é\\\"".repeat(2000));
    let entries = [entry(vec![output("c", json!(source))])];
    for structured in [false, true] {
        let mut args = json!({"view":"result","call_id":"c","max_output_bytes":2048,"index_max":1});
        let mut recovered = String::new();
        for _ in 0..500 {
            let page = run(&entries, args, structured).await;
            recovered.push_str(&text(&page));
            args = page["continuation"].clone();
            if args.is_null() {
                break;
            }
        }
        assert_eq!(recovered, source);
    }
}

#[tokio::test]
async fn minified_match_near_end_is_visible_with_exact_source_recovery() {
    let source = format!("{}needle{}", "é".repeat(10000), "z".repeat(10000));
    let entries = [entry(vec![output("c", json!(source))])];
    let page = run(
        &entries,
        json!({"call_id":"c","grep":"needle","max_output_bytes":2048,"index_max":1}),
        true,
    )
    .await;
    assert!(text(&page).contains("needle"));
    let row = &page["events"][0]["lines"][0];
    let start = row["byte_start"].as_u64().unwrap() as usize;
    let end = row["byte_end"].as_u64().unwrap() as usize;
    assert_eq!(row["text"], source[start..end]);
    let recovery = run(&entries, page["events"][0]["read_arguments"].clone(), true).await;
    assert!(text(&recovery).starts_with("éé"));
}

#[test]
fn invalid_combinations_fail_before_storage() {
    for args in [
        json!({"grep":"["}),
        json!({"view":"result","jaq":"."}),
        json!({"grep":"x","view":"outline"}),
        json!({"view":"result","entry_index":1,"byte_offset":0}),
        json!({"grep":"x","line_byte_offset":0}),
        json!({"context":1}),
        json!({"view":"result","offset":0}),
        json!({"view":"result","limit":501}),
        json!({"grep":"x","context":21}),
        json!({"view":"content","grep":"x"}),
        json!({"view":"content","offset":2}),
    ] {
        assert!(HistoryRead::parse(args.clone()).is_err(), "{args}");
    }
}

#[tokio::test]
async fn exhausted_cursor_resets_line_position_for_next_result() {
    let entries = [entry(vec![
        output("a", json!("short\n")),
        output("b", json!("needle first\nsecond")),
    ])];
    let page = run(
        &entries,
        json!({"view":"result","offset":10,"line_byte_offset":5}),
        false,
    )
    .await;
    assert_eq!(text(&page), "needle first\nsecond");
    assert!(page["continuation"].is_null());
    let page = run(&entries, json!({"grep":"needle","offset":2}), false).await;
    assert_eq!(text(&page), "needle first\n");
    assert_eq!(page["events"][0]["call_id"], "b");
    assert!(page["continuation"].is_null());
}

#[tokio::test]
async fn empty_physical_scan_pages_still_advance() {
    let read = HistoryRead::parse(json!({"grep":"missing","call_id":"c"})).unwrap();
    let page = read
        .render(
            LoadedWindow::Sequential {
                entries: vec![(10, entry(vec![output("c", json!("other"))]))],
                capped: true,
                scanned_through: Some(1000),
            },
            "session",
            false,
        )
        .await
        .unwrap();
    assert_eq!(page["events"], json!([]));
    assert_eq!(page["continuation"]["index_min"], 1001);
    assert_eq!(page["continuation"]["call_id"], "c");
}

#[tokio::test]
async fn nullable_result_controls_preserve_legacy_reads() {
    let entries = [entry(vec![output("c", json!("original"))])];
    let original = run(&entries, json!({"call_id":"c"}), false).await;
    let nulls=run(&entries,json!({"call_id":"c","grep":null,"context":null,"result_offset":null,"line_byte_offset":null}),false).await;
    assert_eq!(original, nulls);
}

#[tokio::test]
async fn source_reads_reject_invalid_utf8_offsets_and_oversized_bodies() {
    let entries = vec![(1, entry(vec![output("c", json!("é\n"))]))];
    let read =
        HistoryRead::parse(json!({"view":"result","offset":1,"line_byte_offset":1})).unwrap();
    assert!(read
        .render(
            LoadedWindow::Sequential {
                entries,
                capped: false,
                scanned_through: Some(1)
            },
            "s",
            false
        )
        .await
        .unwrap_err()
        .contains("UTF-8"));
    let read = ResultRead::default();
    assert!(ResultLines::new(
        &"x".repeat(crate::nats_worker::session_read::SCAN_BYTE_LIMIT + 1),
        &read
    )
    .is_err());
}

#[tokio::test]
async fn result_search_measures_bytes_and_calls_against_legacy_recovery() {
    let source: String = (0..600)
        .map(|i| {
            format!(
                "row {i:04} {} {}\n",
                "detail ".repeat(8),
                if i == 300 { "unique-needle" } else { "padding" }
            )
        })
        .collect();
    let entries = [entry(vec![output("source", json!(source))])];
    let page=run(&entries,json!({"call_id":"source","grep":"unique-needle","context":1,"max_output_bytes":4096,"index_max":1}),false).await;
    assert!(text(&page).contains("unique-needle"));
    let search_bytes = crate::tool::session_json_output(page, false)
        .value
        .to_string()
        .len();
    let mut legacy_bytes = 0;
    let mut legacy_calls = 0;
    let mut found = false;
    let mut args = json!({"call_id":"source","max_output_bytes":4096,"index_max":1});
    for _ in 0..100 {
        let old = run(&entries, args, false).await;
        legacy_calls += 1;
        legacy_bytes += crate::tool::session_json_output(old.clone(), false)
            .value
            .to_string()
            .len();
        if old
            .get("text")
            .unwrap_or(&old["events"][0]["text"])
            .as_str()
            .is_some_and(|s| s.contains("unique-needle"))
        {
            found = true;
            break;
        }
        if let Some(continuation) = old.get("continuation").filter(|c| !c.is_null()) {
            args = continuation.clone();
            args["call_id"] = "source".into();
            args["max_output_bytes"] = 4096.into();
        } else {
            args = json!({"entry_index":1,"byte_offset":old["omitted_ranges"][0]["start"],"call_id":"source","max_output_bytes":4096});
        }
    }
    assert!(legacy_calls > 1);
    assert!(found);
    assert!(search_bytes < legacy_bytes);
    println!("result search: 1 call / {search_bytes} bytes; legacy recovery: {legacy_calls} calls / {legacy_bytes} bytes");
}
