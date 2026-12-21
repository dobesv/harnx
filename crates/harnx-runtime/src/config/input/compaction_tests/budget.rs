use super::*;

const DATA_URL: &str = "data:image/png;base64,AQIDBA==";
/// The stub a shrunk result leaves: its size (`bytes`) depends on the output,
/// so match the handles and the omitted marker around it.
const OMITTED_OUTPUT_START: &str =
    r#"<tool_result name="edit" status="completed" call_id="dropped-call" bytes=""#;
const OMITTED_OUTPUT_END: &str = r#"" output="omitted"/>"#;

fn has_omitted_output(transcript: &str) -> bool {
    transcript
        .split_once(OMITTED_OUTPUT_START)
        .is_some_and(|(_, rest)| {
            rest.split_once(OMITTED_OUTPUT_END)
                .is_some_and(|(bytes, _)| {
                    !bytes.is_empty() && bytes.bytes().all(|b| b.is_ascii_digit())
                })
        })
}

fn budgeted_session(stream: bool) -> (GlobalConfig, Arc<CaptureLog>, Vec<Message>) {
    let output = format!(
        "dropped head {DATA_URL} {}dropped tail",
        "word ".repeat(10000)
    );
    let (config, log) = session_with_middle_output(json!({
        "_meta": {"harnx.dev/compaction": output}
    }));
    let expected = {
        let mut guard = config.write();
        guard.stream = stream;
        let session = guard.session.as_mut().unwrap();
        session.compaction_summary = Some(format!("prior work {DATA_URL}"));
        [2, 4, 5]
            .into_iter()
            .map(|index| session.messages[index].clone())
            .collect()
    };
    (config, log, expected)
}

/// Room the tight budget leaves for the transcript: enough for the kept
/// context and a shrunk stub, far too little for the 10000-word output.
const TIGHT_TRANSCRIPT_TOKENS: usize = 200;

/// A summarizer limit whose 90% compaction budget fits the default system
/// prompt, the 1024-token request overhead and `TIGHT_TRANSCRIPT_TOKENS`.
/// Derived from the prompt so the test keeps exercising transcript reduction
/// when the prompt's wording changes; a fixed limit stops fitting the prompt
/// at all once it grows, and then only the minimum transcript is sent.
fn tight_limit() -> usize {
    let model = Model::new("mock", "summarizer");
    let prompt = model.messages_tokens(&[Message::new(
        MessageRole::System,
        MessageContent::Text(crate::config::compaction::DEFAULT_COMPACT_SYSTEM_PROMPT.into()),
    )]);
    (prompt + 1024 + TIGHT_TRANSCRIPT_TOKENS) * 100 / 90 + 1
}

fn summary_client(limit: usize) -> Arc<MockClient> {
    let mut model = Model::new("mock", "summarizer");
    model.data_mut().max_input_tokens = Some(limit);
    Arc::new(
        MockClient::builder()
            .model(model)
            .add_turn(
                MockTurnBuilder::new()
                    .add_text_chunk("middle summarized")
                    .build(),
            )
            .build(),
    )
}

fn assert_dropped_complement(transcript: &str) {
    let (summarized, kept_block) = transcript.split_once("</transcript>").unwrap();
    for kept in ["remove hex", "hex removed and verified", "\"ok\":true"] {
        assert!(
            !summarized.contains(kept),
            "kept content leaked: {transcript}"
        );
    }
    for dropped in [
        "archived question",
        "archived answer",
        "<tool_call name=\"edit\" call_id=\"dropped-call\">",
    ] {
        assert!(
            summarized.contains(dropped),
            "dropped content missing: {transcript}"
        );
    }
    // The summarizer sees what is replayed, without tool arguments or results.
    for replayed in [
        "remove hex",
        "<tool_call name=\"edit\" call_id=\"edit-1\"/>",
        "hex removed and verified",
    ] {
        assert!(
            kept_block.contains(replayed),
            "replayed context missing: {transcript}"
        );
    }
    assert!(
        !kept_block.contains("\"ok\":true"),
        "kept tool results leaked: {transcript}"
    );
}

fn assert_sanitized_request(client: &MockClient) -> String {
    let history = client.conversation_history();
    let request = &history.conversation_history[0];
    let limit = client.model().max_input_tokens().unwrap() * 90 / 100;
    assert!(client.model().messages_tokens(&request.messages) + 1024 <= limit);
    let transcript = request.messages[1].content.to_text();
    assert!(transcript.contains("prior work [image/png data: 4 bytes]"));
    assert!(!transcript.contains("AQIDBA=="));
    assert_dropped_complement(&transcript);
    transcript
}

fn assert_retention_and_reload(config: &GlobalConfig, log: &CaptureLog, expected: &[Message]) {
    let guard = config.read();
    let session = guard.session.as_ref().unwrap();
    assert_eq!(view(&session.messages), view(expected));
    let archived = serde_json::to_string(&session.compressed_messages).unwrap();
    assert!(
        archived.contains(DATA_URL),
        "sanitization must not edit source messages"
    );
    drop(guard);
    reload(config, log);
    assert_eq!(
        view(&config.read().session.as_ref().unwrap().messages),
        view(expected)
    );
}

#[tokio::test]
async fn compaction_budgets_sanitized_complement_without_changing_kept_set() {
    for stream in [false, true] {
        let (config, log, expected) = budgeted_session(stream);
        let client = summary_client(tight_limit());
        let _guard = TestStateGuard::new(Some(client.clone())).await;
        Config::compact_session(&config).await.unwrap();
        let transcript = assert_sanitized_request(&client);
        assert!(has_omitted_output(&transcript), "{transcript}");
        assert_retention_and_reload(&config, &log, &expected);
    }
}

#[tokio::test]
async fn compaction_sanitizes_dropped_output_before_budget_reduction_is_needed() {
    let (config, log, expected) = budgeted_session(false);
    let client = summary_client(100_000);
    let _guard = TestStateGuard::new(Some(client.clone())).await;
    Config::compact_session(&config).await.unwrap();
    let transcript = assert_sanitized_request(&client);
    assert!(transcript.contains("dropped head [image/png data: 4 bytes]"));
    assert!(!has_omitted_output(&transcript), "{transcript}");
    assert_retention_and_reload(&config, &log, &expected);
}
