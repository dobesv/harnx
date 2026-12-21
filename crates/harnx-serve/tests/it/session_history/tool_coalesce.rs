//! `history_tool_coalesce` in JSON history responses and the opt-in SSE companion.
use super::*;

const KEY: &str = "metis_session_wait\u{1f}{\"prompt_id\":\"p1\",\"session_id\":\"s1\"}";

fn keyed_entries() -> Vec<(u64, SessionLogEntry)> {
    let mut entries = entries();
    for (seq, entry) in &mut entries {
        if let (18, SessionLogEntry::ToolResults { results, .. }) = (seq, entry) {
            for result in results {
                result.coalesce_key = Some(KEY.into());
            }
        }
    }
    entries
}

#[tokio::test]
async fn json_history_maps_projected_tool_call_ids_to_persisted_keys() -> Result<()> {
    let Some(f) = fixture_with_entries(true, keyed_entries()).await? else {
        return Ok(());
    };
    let response = f.rpc("session/get", json!({})).await?;
    assert_eq!(response.status(), StatusCode::OK);
    let get = response.json::<Value>().await?["result"].clone();
    let call = &get["history_snapshot"][2];
    assert_eq!(call["toolCalls"][0]["id"], "retained-round");
    assert_eq!(get["history_tool_coalesce"], json!({"retained-round": KEY}));

    let marker = f
        .history(json!({"from_seq":15,"to_seq":19,"limit":1}))
        .await?;
    assert_eq!(marker["history_tool_coalesce"], json!({}));
    let user = f.history(json!({"cursor":marker["next_cursor"]})).await?;
    assert_eq!(user["history_tool_coalesce"], json!({}));
    let round = f.history(json!({"cursor":user["next_cursor"]})).await?;
    assert_eq!(
        round["history_tool_coalesce"],
        json!({"retained-round": KEY})
    );
    Ok(())
}

#[tokio::test]
async fn unkeyed_history_still_returns_an_empty_map() -> Result<()> {
    let Some(f) = fixture_with_entries(true, entries()).await? else {
        return Ok(());
    };
    let response = f.rpc("session/get", json!({})).await?;
    let get = response.json::<Value>().await?["result"].clone();
    assert_eq!(get["history_tool_coalesce"], json!({}));
    Ok(())
}

#[tokio::test]
async fn sse_tool_coalesce_companion_requires_its_own_token() -> Result<()> {
    let Some(f) = fixture_with_entries(true, keyed_entries()).await? else {
        return Ok(());
    };
    let plain = attach(&f, None).await?;
    let reasoning_only = attach(&f, Some("history-reasoning")).await?;
    let coalesce_only = attach(&f, Some("tool-coalesce")).await?;
    let both = attach(&f, Some("tool-coalesce, history-reasoning")).await?;
    for events in [&plain, &reasoning_only] {
        assert!(events
            .iter()
            .all(|event| event["name"] != "history_tool_coalesce"));
    }
    let index = snapshot_index(&coalesce_only);
    assert_eq!(
        coalesce_only[index + 1],
        json!({"type":"CUSTOM","name":"history_tool_coalesce","value":{"retained-round":KEY}})
    );
    let index = snapshot_index(&both);
    assert_eq!(both[index + 1]["name"], "history_reasoning");
    assert_eq!(both[index + 2]["name"], "history_tool_coalesce");
    assert_eq!(both[index + 2]["value"], json!({"retained-round": KEY}));
    for events in [&plain, &reasoning_only, &coalesce_only, &both] {
        assert!(events[snapshot_index(events)].get("rawEvent").is_none());
    }
    Ok(())
}
