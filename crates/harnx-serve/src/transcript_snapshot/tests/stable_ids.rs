use super::*;
use std::collections::HashSet;

fn log(entries: Vec<Value>) -> Vec<(u64, SessionLogEntry)> {
    (1..)
        .zip(entries)
        .map(|(seq, entry)| (seq, serde_json::from_value(entry).unwrap()))
        .collect()
}

/// Every kind of row whose ID the log doesn't hold, ending in a tool round
/// that has no results yet.
fn unidentified_rows() -> Vec<(u64, SessionLogEntry)> {
    let edited = [
        json!({"type":"cancel"}),
        json!({"type":"message","role":"assistant","content":"edited reply"}),
        json!({"type":"message","role":"assistant","content":"edited reply"}),
    ];
    log(vec![
        json!({"type":"message","id":"prompt","role":"user","content":"start"}),
        json!({"type":"tool_calls","text":"looking","calls":[
            {"id":"call-a","name":"read","arguments":{}},
            {"name":"read","arguments":{}},
        ]}),
        json!({"type":"tool_results","results":[
            {"id":"call-a","name":"read","output":"a"},
            {"name":"read","output":"b"},
        ]}),
        json!({"type":"sub_agent_started","agent":"helper","session_id":"child"}),
        json!({"type":"cancel"}),
        json!({"type":"message","id":"runtime-note-v1-logged","role":"user",
            "content":"[Runtime note] Started sub-agent 'helper' in session child."}),
        json!({"type":"message","role":"assistant","content":"replaced"}),
        json!({"type":"edit_entries","from":7,"to":7,
            "replacements": edited.map(|entry| entry.to_string())}),
        json!({"type":"tool_calls","text":"waiting","calls":[{"name":"read","arguments":{}}]}),
    ])
}

fn read(entries: &[(u64, SessionLogEntry)], preserve_pending: bool) -> HistorySnapshot {
    HistorySnapshot::from_entries(entries, &Session::default(), preserve_pending).unwrap()
}

fn row_ids(messages: &[AgUiMessage]) -> Vec<String> {
    messages.iter().map(|row| row.id().to_string()).collect()
}

#[test]
fn repeated_reads_return_identical_rows_and_companions() {
    let entries = unidentified_rows();
    for preserve_pending in [false, true] {
        let first = read(&entries, preserve_pending);
        assert_eq!(first, read(&entries, preserve_pending));
        let ids = row_ids(&first.messages);
        assert_eq!(ids.iter().collect::<HashSet<_>>().len(), ids.len());
        for id in first.runtime_notes.keys() {
            assert!(ids.contains(id));
        }
        assert_eq!(first.runtime_notes.len(), 4);
    }
}

#[test]
fn row_ids_survive_later_appends_and_a_round_settling() {
    let mut entries = unidentified_rows();
    let before = row_ids(&read(&entries, true).messages);
    entries.extend([
        (
            10,
            serde_json::from_value(
                json!({"type":"tool_results","results":[{"name":"read","output":"c"}]}),
            )
            .unwrap(),
        ),
        (
            11,
            serde_json::from_value(json!({"type":"message","role":"assistant","content":"done"}))
                .unwrap(),
        ),
    ]);
    let after = row_ids(&read(&entries, false).messages);
    assert_eq!(after[..before.len()], before);
    assert_eq!(after.len(), before.len() + 2);
}

#[test]
fn session_get_and_session_history_agree_on_row_ids() {
    let entries = unidentified_rows();
    let (paged, notes) = crate::session_history::runtime_note_test_projection(&entries).unwrap();
    let snapshot = read(&entries, false);
    assert_eq!(row_ids(&snapshot.messages), row_ids(&paged));
    assert_eq!(snapshot.runtime_notes, notes);
}

#[test]
fn logged_ids_keep_their_wire_mapping() {
    let ids = row_ids(&read(&unidentified_rows(), false).messages);
    for id in ["prompt", "runtime-note-v1-logged"] {
        assert!(ids.contains(&crate::ag_ui_sync::wire_message_id(id).to_string()));
    }
}
