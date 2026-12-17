use super::*;
use crate::session_history::read::HistoryRead;
use harnx_core::{
    message::{MessageContent, MessageRole},
    session::ToolOutput,
};
mod formats;
mod paging;
mod review;

fn message(text: &str) -> SessionLogEntry {
    SessionLogEntry::Message {
        id: None,
        role: MessageRole::User,
        content: MessageContent::Text(text.into()),
        timestamp: None,
        fence_token: None,
    }
}

async fn discovered_id(entries: &[SessionLogEntry], call_id: Option<&str>) -> Value {
    let page = render(
        entries,
        json!({"view":"outline","call_id":call_id}),
        "own",
        false,
    )
    .await
    .unwrap();
    page["events"][0]["id"].clone()
}

fn results() -> SessionLogEntry {
    let output = |id: &str, output: Value| ToolOutput {
        id: Some(id.into()),
        name: "fetch".into(),
        output,
        markdown: None,
        content: Vec::new(),
        user_surfaces: Vec::new(),
        switch_agent: None,
        coalesce_key: None,
    };
    SessionLogEntry::ToolResults {
        handoff_selection: None,
        results: vec![
            output("a", json!({"unrelated":"x".repeat(50000)})),
            output(
                "b",
                json!({"content":[{"type":"text","text":json!({"padding":"é\\\"".repeat(6000),"target":{"answer":42}}).to_string()}]}),
            ),
        ],
        timestamp: None,
    }
}

async fn render(
    entries: &[SessionLogEntry],
    args: Value,
    session: &str,
    structured: bool,
) -> Result<Value, String> {
    let request = HistoryRead::parse(args)?;
    let all: Vec<_> = entries
        .iter()
        .cloned()
        .enumerate()
        .map(|(i, e)| (i as u64 + 1, e))
        .collect();
    let window = match request.resolved().mode {
        ReadMode::Sequential(_) => LoadedWindow::Sequential {
            scanned_through: Some(all.len() as u64),
            entries: all,
            capped: false,
        },
        ReadMode::Continuation { entry_index, .. } => LoadedWindow::Continuation {
            entries: all.into_iter().filter(|(i, _)| *i == entry_index).collect(),
        },
    };
    request.render(window, session, structured).await
}

#[tokio::test]
async fn chronological_outline_is_bounded_filterable_and_marks_compactions() {
    let entries = vec![
        message("first prompt"),
        SessionLogEntry::Compress {
            prompt: "first summary".into(),
        },
        message("second prompt"),
        SessionLogEntry::Compress {
            prompt: "second summary".into(),
        },
        results(),
    ];
    for structured in [false, true] {
        let page = render(
            &entries,
            json!({"view":"outline","max_output_bytes":2048}),
            "own",
            structured,
        )
        .await
        .unwrap();
        assert_eq!(page["view"], "outline");
        assert!(
            crate::tool::session_json_output(page.clone(), structured)
                .value
                .to_string()
                .len()
                <= 2048
        );
        assert!(!page.to_string().contains(&"x".repeat(1000)));
        let filtered = render(
            &entries,
            json!({"view":"outline","types":["compress"]}),
            "own",
            structured,
        )
        .await
        .unwrap();
        assert_eq!(filtered["events"].as_array().unwrap().len(), 2);
        assert_eq!(filtered["events"][0]["boundary"], "compaction");
        let none = render(
            &entries,
            json!({"view":"outline","text_regex":"no matches here"}),
            "own",
            structured,
        )
        .await
        .unwrap();
        assert_eq!(none["events"], json!([]));
        assert_eq!(none["truncated"], false);
    }
}

#[tokio::test]
async fn ids_survive_appends_but_reject_other_sessions_edits_and_call_projections() {
    let mut entries = vec![results()];
    let id = discovered_id(&entries, Some("b")).await;
    let args = json!({"select":id,"call_id":"b","max_output_bytes":2048});
    entries.push(message("append"));
    let selected = render(&entries, args.clone(), "own", false).await.unwrap();
    assert_eq!(selected["entry_index"], 1);
    assert!(!selected["text"].as_str().unwrap().contains("unrelated"));
    assert!(render(&entries, args.clone(), "other", false)
        .await
        .unwrap_err()
        .contains("foreign"));
    let mut wrong = args.clone();
    wrong["call_id"] = "a".into();
    assert!(render(&entries, wrong, "own", false)
        .await
        .unwrap_err()
        .contains("Stale"));
    let mut wrong = args.clone();
    wrong.as_object_mut().unwrap().remove("call_id");
    assert!(render(&entries, wrong, "own", false)
        .await
        .unwrap_err()
        .contains("Stale"));
    entries[0] = message("rewritten entry at same sequence");
    let mut changed = args;
    changed.as_object_mut().unwrap().remove("call_id");
    assert!(render(&entries, changed, "own", false)
        .await
        .unwrap_err()
        .contains("Stale"));
}

#[tokio::test]
async fn explicit_source_pointer_outlines_and_selects_original_json_without_unwrapping() {
    let entries = vec![results()];
    let id = discovered_id(&entries, Some("b")).await;
    let outline = render(&entries,json!({"view":"outline","select":id,"call_id":"b","content_pointer":"/results/0/output/content/0/text","max_output_bytes":8192}),"own",false).await.unwrap();
    assert_eq!(outline["encoding"], "original_text");
    assert_eq!(outline["outline"]["language"], "json");
    let selected = render(&entries,json!({"select":id,"call_id":"b","content_pointer":"/results/0/output/content/0/text","section":"/target"}),"own",false).await.unwrap();
    assert_eq!(selected["text"], "\"target\":{\"answer\":42}");
    let envelope = render(
        &entries,
        json!({"view":"outline","select":id,"call_id":"b","content_pointer":"/results/0/output"}),
        "own",
        false,
    )
    .await
    .unwrap();
    assert_eq!(envelope["encoding"], "serialized_json");
    assert!(envelope["outline"]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["qualified"] == "/content"));
    assert!(!envelope["outline"]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["qualified"] == "/target"));
}

#[tokio::test]
async fn selected_source_continuations_round_trip_utf8_under_both_envelopes() {
    let source = format!(
        "# Same\n{}\n## Child\n{}\n# Same\nlast\n",
        "é\\\"\n".repeat(250),
        "body\n".repeat(500)
    );
    let entries = vec![message(&source)];
    let id = discovered_id(&entries, None).await;
    let outline = render(
        &entries,
        json!({"view":"outline","select":id,"content_pointer":"/content","language":"markdown"}),
        "own",
        false,
    )
    .await
    .unwrap();
    let section = outline["outline"]["entries"][0]["id"].clone();
    assert!(render(
        &entries,
        json!({"select":id,"content_pointer":"/content","section":"Same","language":"markdown"}),
        "own",
        false
    )
    .await
    .unwrap_err()
    .contains("Ambiguous"));
    for structured in [false, true] {
        let mut args = json!({"select":id,"content_pointer":"/content","section":section,"language":"markdown","max_output_bytes":2048});
        let mut collected = String::new();
        let mut calls = 0;
        loop {
            let page = render(&entries, args, "own", structured).await.unwrap();
            assert!(
                crate::tool::session_json_output(page.clone(), structured)
                    .value
                    .to_string()
                    .len()
                    <= 2048
            );
            assert_eq!(
                page["byte_offset"].as_u64().unwrap() as usize,
                collected.len()
            );
            collected.push_str(page["text"].as_str().unwrap());
            calls += 1;
            assert!(calls < 100);
            if page["complete"] == true {
                break;
            }
            args = page["continuation"].clone();
        }
        let end = source.rfind("# Same").unwrap();
        assert_eq!(collected, &source[..end]);
    }
}

#[test]
fn invalid_navigation_combinations_are_rejected_before_loading() {
    for args in [
        json!({"view":"bad"}),
        json!({"view":"outline","jaq":"."}),
        json!({"view":"outline","head_lines":1}),
        json!({"view":"outline","byte_offset":0}),
        json!({"view":"outline","content_pointer":"/content"}),
        json!({"select":"/not-a-history-id"}),
        json!({"section":"x"}),
    ] {
        assert!(HistoryRead::parse(args.clone()).is_err(), "{args}");
    }
}
