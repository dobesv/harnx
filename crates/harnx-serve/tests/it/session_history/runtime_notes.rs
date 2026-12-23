use super::*;
use harnx_core::message::{MessageContent, MessageRole};

pub(super) fn message(id: &str, role: MessageRole, text: &str) -> SessionLogEntry {
    SessionLogEntry::Message {
        id: Some(id.into()),
        role,
        content: MessageContent::Text(text.into()),
        timestamp: None,
        fence_token: None,
    }
}

pub(super) fn noted_entries() -> Vec<(u64, SessionLogEntry)> {
    vec![
        (
            1,
            message(
                "runtime-note-v1-old",
                MessageRole::User,
                "[Runtime note] PRIVATE old owner's note",
            ),
        ),
        (
            2,
            message(
                "ordinary-user",
                MessageRole::User,
                "[Runtime note] ordinary user text",
            ),
        ),
        (
            3,
            message(
                "runtime-note-v1-assistant",
                MessageRole::Assistant,
                "[Runtime note] assistant text",
            ),
        ),
        (
            4,
            message(
                "runtime-note-v1-last",
                MessageRole::User,
                "[Runtime note] last note",
            ),
        ),
        (
            5,
            serde_json::from_value(json!({"type":"turn_end","through_seq":4,"fence_token":1}))
                .unwrap(),
        ),
    ]
}

#[tokio::test]
async fn runtime_notes_routes_scope_maps_to_rows_and_preserve_authorization() -> Result<()> {
    let Some(f) = fixture_with_entries(true, noted_entries()).await? else {
        return Ok(());
    };
    let get: Value = f.rpc("session/get", json!({})).await?.json().await?;
    let rows = get["result"]["history_snapshot"].as_array().unwrap();
    let first_id = rows[0]["id"].as_str().unwrap();
    let last_id = rows[3]["id"].as_str().unwrap();
    let notes = json!({first_id:"Runtime note", last_id:"Runtime note"});
    assert_eq!(get["result"]["history_runtime_notes"], notes);
    let first = f
        .history(json!({"from_seq":1,"to_seq":4,"limit":1}))
        .await?;
    assert_eq!(
        first["history_runtime_notes"],
        json!({first_id:"Runtime note"})
    );
    let mut page = first.clone();
    for expected in [json!({}), json!({}), json!({last_id:"Runtime note"})] {
        page = f.history(json!({"cursor":page["next_cursor"]})).await?;
        assert_eq!(page["history_runtime_notes"], expected);
    }
    assert!(page["next_cursor"].is_null());
    let events = attach(&f, Some("runtime-notes")).await?;
    let snapshot = snapshot_index(&events);
    assert_eq!(events[snapshot - 1]["name"], "history_snapshot_start");
    assert_eq!(
        events[snapshot]["messages"],
        get["result"]["history_snapshot"]
    );
    assert_eq!(events[snapshot + 1]["name"], "session_compaction");
    assert_eq!(events[snapshot + 1]["value"], json!({"compaction":null}));
    assert_eq!(events[snapshot + 2]["name"], "history_runtime_notes");
    assert_eq!(events[snapshot + 2]["value"], notes);
    for user in ["bob", "stranger", ""] {
        super::assert_hidden(&f, user, &first["next_cursor"]).await?;
    }
    for method in ["session/get", "session/history"] {
        let params = if method == "session/get" {
            json!({})
        } else {
            json!({"from_seq":1,"to_seq":4,"limit":4})
        };
        let response = f
            .request(Method::POST, "history", "admin")
            .json(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}))
            .send()
            .await?;
        assert_eq!(response.status(), StatusCode::OK);
        let body: Value = response.json().await?;
        assert_eq!(body["result"]["history_runtime_notes"], notes);
    }
    let http = f
        .request(
            Method::GET,
            "history/history?from_seq=1&to_seq=4&limit=1",
            "alice",
        )
        .send()
        .await?;
    assert_eq!(http.status(), StatusCode::OK);
    assert_eq!(http.json::<Value>().await?, first);
    Ok(())
}

/// A client that saved a row's ID from one read has to find it in the next,
/// whichever kind of row it was.
#[tokio::test]
async fn session_get_repeats_every_row_id_across_reads() -> Result<()> {
    let entries = (1..)
        .zip([
            json!({"type":"message","id":"prompt","role":"user","content":"start"}),
            json!({"type":"tool_calls","text":"looking","calls":[
            {"id":"call-a","name":"read","arguments":{}}]}),
            json!({"type":"tool_results","results":[
            {"id":"call-a","name":"read","output":"a"}]}),
            json!({"type":"cancel"}),
        ])
        .map(|(seq, entry)| Ok((seq, serde_json::from_value(entry)?)))
        .collect::<Result<Vec<_>>>()?;
    let Some(f) = super::fixture_with_entries(true, entries).await? else {
        return Ok(());
    };
    let first: Value = f.rpc("session/get", json!({})).await?.json().await?;
    let second: Value = f.rpc("session/get", json!({})).await?.json().await?;
    let rows = first["result"]["history_snapshot"].as_array().unwrap();
    assert_eq!(rows.len(), 4);
    for key in ["history_snapshot", "history_runtime_notes"] {
        assert_eq!(first["result"][key], second["result"][key]);
    }
    Ok(())
}
