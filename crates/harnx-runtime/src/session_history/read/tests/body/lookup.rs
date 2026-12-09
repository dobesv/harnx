//! Which result a body read finds, and where the work runs.

use super::*;

/// A provider that reuses ids gives two rounds the same `c1`. The body view
/// reads the earliest at or after `index_min`, says which entry in its
/// header, and the later one is reached with an `index_min` past it.
#[test]
fn a_reused_call_id_reads_the_earliest_round_from_index_min() {
    let entries = vec![
        tool_calls(&[("c1", "bash")]),
        result_entry(&[("c1", "bash", text_output("first round"))]),
        tool_calls(&[("c1", "bash")]),
        result_entry(&[("c1", "bash", text_output("second round"))]),
    ];
    let response = plain(&entries, json!({"call_id": "c1", "view": "body"})).unwrap();
    assert!(text(&response).starts_with("[call_id \"c1\" (bash), entry 2:"));
    assert_eq!(rows(&response), "1: first round");
    let response = plain(
        &entries,
        json!({"call_id": "c1", "view": "body", "index_min": 3}),
    )
    .unwrap();
    assert!(text(&response).starts_with("[call_id \"c1\" (bash), entry 4:"));
    assert_eq!(rows(&response), "1: second round");
    let declaration =
        serde_json::to_value(crate::session_history::tool_declaration().parameters).unwrap();
    let description = declaration["properties"]["call_id"]["description"]
        .as_str()
        .unwrap();
    assert!(description.contains("earliest result"), "{description}");
}

/// Finding, searching and fitting a body is CPU work, so the provider's
/// response runs it on a blocking thread. With one async worker, a task
/// spawned before the read can only run during it if the read gave the
/// worker back.
#[tokio::test(flavor = "current_thread")]
async fn a_body_read_leaves_the_async_worker_free() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let body: String = (0..200_000).map(|n| format!("line {n}\n")).collect();
    let entries = session(&body);
    let request =
        HistoryRead::parse(json!({"call_id": "c1", "view": "body", "grep": "^line 199999$"}))
            .expect("parse");
    let window = scan(&entries, &request, None);
    let ticks = std::sync::Arc::new(AtomicUsize::new(0));
    let ticker = tokio::spawn({
        let ticks = ticks.clone();
        async move {
            loop {
                ticks.fetch_add(1, Ordering::SeqCst);
                tokio::task::yield_now().await;
            }
        }
    });
    let output = request.respond(window, "s", false).await.expect("read");
    assert!(ticks.load(Ordering::SeqCst) > 0, "the read held the worker");
    ticker.abort();
    assert!(text(&output.value).contains("200000: line 199999"));
}
