use super::*;

#[tokio::test]
async fn nats_result_search_bounds_script_and_model_shapes_without_mutating_history(
) -> anyhow::Result<()> {
    let entry = SessionLogEntry::ToolResults {
        results: vec![harnx_core::session::ToolOutput {
            id: Some("source-call".into()),
            name: "fetch".into(),
            output: json!({"content":[{"type":"text","text":format!("{}needle\n", "é".repeat(10000))}]}),
            markdown: None,
            content: vec![],
            user_surfaces: vec![],
            switch_agent: None,
        }],
        handoff_selection: None,
        timestamp: None,
    };
    let (_broker, provider) = provider_with_history(&[entry]).await?;
    for structured in [false, true] {
        let output = call(
            &provider,
            json!({"call_id":"source-call","grep":"needle","context":1,"max_output_bytes":2048}),
            structured,
        )
        .await
        .map_err(|_| anyhow::anyhow!("result search failed"))?;
        assert!(output.value.to_string().len() <= 2048);
        let page: Value = serde_json::from_str(
            output.value["content"][0]["text"]
                .as_str()
                .context("text")?,
        )?;
        assert_eq!(page["events"][0]["call_id"], "source-call");
        assert!(page["events"][0]["lines"][0]["text"]
            .as_str()
            .unwrap()
            .contains("needle"));
        assert_eq!(
            output.value.get("structuredContent"),
            structured.then_some(&page)
        );
    }
    let after = page(&provider, json!({"view":"outline"})).await?;
    assert_eq!(after["events"].as_array().unwrap().len(), 1);
    provider.config.write().session = None;
    assert!(matches!(
        call(&provider, json!({"grep":"needle"}), false).await,
        Err(ToolError::Recoverable(_))
    ));
    Ok(())
}
