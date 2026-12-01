use super::*;

#[tokio::test]
async fn nats_history_navigation_bounds_both_shapes_and_rejects_foreign_ids() -> anyhow::Result<()>
{
    let mut entry = seeded_message();
    if let SessionLogEntry::Message { content, .. } = &mut entry {
        *content = MessageContent::Text("# Original\nbody\n## Target\nexact old detail\n".into());
    }
    let entries = [entry];
    let (_broker, provider) = provider_with_history(&entries).await?;
    let own = provider
        .config
        .read()
        .session
        .clone()
        .context("active session")?;
    let initial = page(&provider, json!({"view":"outline"})).await?;
    let id = initial["events"][0]["id"].clone();
    for structured in [false, true] {
        let output = call(&provider,json!({"select":id,"content_pointer":"/content","section":"Target","language":"markdown","max_output_bytes":2048}),structured).await.map_err(|_|anyhow::anyhow!("section read failed"))?;
        assert!(output.value.to_string().len() <= 2048);
        let payload: Value = serde_json::from_str(
            output.value["content"][0]["text"]
                .as_str()
                .context("text")?,
        )?;
        assert_eq!(payload["text"], "## Target\nexact old detail\n");
        assert_eq!(
            output.value.get("structuredContent"),
            structured.then_some(&payload)
        );
    }
    let js = {
        let config = provider.config.read().clone();
        config.nats_jetstream("history-test").await?
    };
    let own_log = NatsSessionLog::new(js.clone(), own.storage_key());
    let before = own_log.load_window_async(None, None).await?;
    let foreign = Session {
        id: "hist02".into(),
        ..own
    };
    let foreign_log = NatsSessionLog::new_with_replicas(js, foreign.storage_key(), 1);
    foreign_log.append_event_async(&entries[0]).await?;
    provider.config.write().session = Some(foreign);
    assert!(matches!(
        call(&provider, json!({"select":id}), false).await,
        Err(ToolError::Recoverable(_))
    ));
    provider.config.write().session = None;
    assert!(matches!(
        call(&provider, json!({"view":"outline"}), false).await,
        Err(ToolError::Recoverable(_))
    ));
    let after = own_log.load_window_async(None, None).await?;
    assert_eq!(before.scanned_through, after.scanned_through);
    assert_eq!(before.entries.len(), after.entries.len());
    Ok(())
}
