use super::*;
use serde_json::json;

fn request(id: &str, round: u64) -> SessionLogEntry {
    entry(
        json!({"type":"interaction_requested","tool_round_seq":round,"tool_call_id":"interactive","interaction_id":id,"producer":"","step_path":[],"key":"","kind":"unrecognized","payload":null,"summary":"","chain_version":"","checkpoint":"","fence_token":1}),
    )
}

#[tokio::test]
async fn pending_interaction_conversion_and_manifest_order_match_materialized() -> Result<()> {
    // Request conversion copies typed fields; it doesn't validate kind, payload,
    // or empty strings. Treating these as malformed and skipping them changes parity.
    let requests = [
        request("first", 1),
        request("other-round", 99),
        request("second", 1),
    ];
    for row in &requests {
        assert!(harnx_runtime::interactions::interaction_request_from_entry(row).is_some());
    }
    let mut entries = vec![
        calls("interactive"),
        requests[0].clone(),
        message(
            Some("unrelated"),
            harnx_core::message::MessageRole::User,
            "unrelated",
        ),
        requests[1].clone(),
        requests[2].clone(),
    ];
    let mut fixture = Fixture::new(&entries).await?;
    for (manifest, expected_ids) in [
        (
            vec!["missing", "second", "other-round", "first", "absent"],
            vec!["second", "first"],
        ),
        (
            vec!["missing", "first", "other-round", "second"],
            vec!["first", "second"],
        ),
        (vec!["missing", "other-round", "absent"], vec![]),
    ] {
        let ready = entry(
            json!({"type":"suspension_ready","tool_round_seq":1,"pending":manifest,"fence_token":1}),
        );
        fixture.log.append_event_async(&ready).await?;
        entries.push(ready);
        let materialized =
            harnx_runtime::interactions::derive_pending_interactions(&raw(&entries))?;
        assert_eq!(
            materialized
                .iter()
                .map(|p| p.interaction_id.as_str())
                .collect::<Vec<_>>(),
            expected_ids
        );
        let source = fixture.source(true).await?;
        assert_eq!(
            source
                .projection()
                .replay()
                .pending_interaction_sources()
                .len(),
            materialized.len()
        );
        let mut actual = events(source.hydration_stream(
            SnapshotFeatures::default(),
            None,
            None,
            OutputBudget {
                chunk_bytes: 1,
                queue_slots: 2,
            },
        ))
        .await?;
        let mut expected = reference(&raw(&entries), SnapshotFeatures::default(), true)?;
        normalize_ids(&mut actual);
        normalize_ids(&mut expected);
        assert_eq!(actual, expected);
        let value = &actual.last().unwrap()["value"];
        if let Some(first) = expected_ids.first() {
            assert_eq!(value["interaction_id"], *first);
            assert_eq!(value["pending_count"], expected_ids.len() - 1);
        } else {
            assert!(value.is_null());
        }
    }
    Ok(())
}

#[test]
fn malformed_interaction_fields_fail_typed_decode_before_request_conversion() {
    let valid = serde_json::to_value(request("request", 1)).unwrap();
    for (field, invalid) in [
        ("kind", json!(7)),
        ("step_path", json!(false)),
        ("tool_round_seq", json!("invalid")),
        ("summary", Value::Null),
    ] {
        let mut row = valid.clone();
        row[field] = invalid;
        assert!(
            serde_json::from_value::<SessionLogEntry>(row).is_err(),
            "{field}"
        );
    }
    let mut missing = valid;
    missing.as_object_mut().unwrap().remove("kind");
    assert!(serde_json::from_value::<SessionLogEntry>(missing).is_err());
    // None means the enum variant isn't InteractionRequested, not invalid payload.
    assert!(
        harnx_runtime::interactions::interaction_request_from_entry(&message(
            Some("unrelated"),
            harnx_core::message::MessageRole::User,
            "unrelated"
        ))
        .is_none()
    );
}

#[tokio::test]
async fn pending_interaction_fetch_and_stream_identity_failures_are_not_skipped() -> Result<()> {
    for delete_stream in [false, true] {
        let entries = [
            calls("interactive"),
            request("first", 1),
            entry(
                json!({"type":"suspension_ready","tool_round_seq":1,"pending":["first"],"fence_token":1}),
            ),
        ];
        let mut fixture = Fixture::legacy(&entries).await?;
        let source = fixture.source(true).await?;
        if delete_stream {
            fixture.js.delete_stream(&fixture.stream_name).await?;
        } else {
            fixture.delete(2).await?;
        }
        // Exercise controls directly, without preflight masking a failed refetch.
        let output = sse_output::produce(OutputBudget::default(), move |writer| async move {
            source
                .write_controls(&writer, None)
                .await
                .map_err(std::io::Error::other)
        });
        assert!(
            events(output).await.is_err(),
            "source loss must not become pending_interaction: null"
        );
    }
    Ok(())
}
