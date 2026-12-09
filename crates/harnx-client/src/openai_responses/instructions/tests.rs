use super::*;
use crate::ChatCompletionsData;
use harnx_core::message::{Message, MessageContent, MessageContentToolCalls, MessageRole};
use harnx_core::tool::{ReasoningProtocol, ReasoningProvenance, ToolCall, ToolResult};

pub(crate) fn data() -> ChatCompletionsData {
    ChatCompletionsData {
        messages: vec![
            Message::new(
                MessageRole::System,
                MessageContent::Text("Reusable guidance".into()),
            ),
            Message::new(MessageRole::User, MessageContent::Text("Hello".into())),
        ],
        temperature: None,
        top_p: None,
        functions: None,
        stream: false,
        attachments_dir: None,
    }
}

#[test]
fn instruction_config_accepts_both_modes_and_rejects_typos() {
    for backend in ["openai", "codex"] {
        let omitted: crate::ClientConfig = serde_json::from_value(json!({"type":backend})).unwrap();
        assert!(serde_json::to_value(omitted)
            .unwrap()
            .get("responses_instructions")
            .is_none());
        for placement in ["developer", "top_level"] {
            let config: crate::ClientConfig = serde_yaml::from_str(&format!(
                "type: {backend}\nresponses_instructions: {placement}\n"
            ))
            .unwrap();
            assert_eq!(
                serde_json::to_value(config).unwrap()["responses_instructions"],
                placement
            );
        }
        assert!(serde_json::from_value::<crate::ClientConfig>(json!({
            "type":backend, "responses_instructions":"typo"
        }))
        .is_err());
    }
}

#[test]
fn placement_is_model_and_endpoint_aware() {
    for (name, affected) in [
        ("gpt-5.6-sol", false),
        ("gpt-6.1-sol", false),
        ("gpt-6-luna", false),
        ("gpt-6.2-sol", true),
        ("gpt-6.2-astra-2026-11-01", true),
        ("gpt-6.3-sol", true),
        ("gpt-7-preview", true),
        ("gpt-6.20-sol", true),
        ("custom-gpt-6.2-sol", false),
        ("gpt-6.2ish", false),
        ("custom", false),
    ] {
        let model = Model::new("arbitrary-client-name", name);
        for first_party in [false, true] {
            assert_eq!(
                resolve(None, &model, first_party) == ResponsesInstructions::Developer,
                affected && first_party,
                "{name}, first_party={first_party}"
            );
            for configured in [
                ResponsesInstructions::TopLevel,
                ResponsesInstructions::Developer,
            ] {
                assert_eq!(resolve(Some(configured), &model, first_party), configured);
            }
        }
    }
    let mut alias = Model::new("renamed-client", "my-alias:high");
    alias.data_mut().real_name = Some("gpt-6.2-sol".into());
    assert_eq!(
        resolve(None, &alias, true),
        ResponsesInstructions::Developer
    );
}

#[test]
fn developer_prefix_preserves_multimodal_tool_history_and_reasoning() {
    let model = Model::new("openai", "gpt-6.2-sol");
    let call = ToolCall::new(
        "lookup".into(),
        json!({}),
        Some("call-1".into()),
        Some("encrypted".into()),
    )
    .with_provenance(Some(ReasoningProvenance {
        protocol: ReasoningProtocol::OpenAiEncryptedReasoning,
        model: Some(model.real_name().into()),
    }));
    let mut history = data();
    history.messages[0].content = serde_json::from_value(json!([
        {"type":"text", "text":"Reusable guidance"},
        {"type":"text", "text":"Second paragraph"},
    ]))
    .unwrap();
    history.messages[1].content = serde_json::from_value(json!([
        {"type":"text", "text":"Inspect this image"},
        {"type":"image_url", "image_url":{"url":"data:image/png;base64,aGVsbG8="}},
    ]))
    .unwrap();
    history.messages.push(Message::new(
        MessageRole::Tool,
        MessageContent::ToolCalls(MessageContentToolCalls::new(
            vec![ToolResult::new(call, json!({"ok":true}))],
            String::new(),
            None,
        )),
    ));
    let mut legacy_history = data();
    legacy_history.messages = history.messages.clone();
    let legacy = crate::openai_responses::openai_build_responses_body(
        legacy_history,
        &model,
        ResponsesInstructions::TopLevel,
    );
    let developer = crate::openai_responses::openai_build_responses_body(
        {
            let mut copy = data();
            copy.messages = history.messages.clone();
            copy
        },
        &model,
        ResponsesInstructions::Developer,
    );
    let input = developer["input"].as_array().unwrap();
    assert!(developer.get("instructions").is_none());
    assert_eq!(
        input[0],
        json!({"type":"message", "role":"developer", "content":[
            {"type":"input_text", "text":"Reusable guidance\n\nSecond paragraph"}
        ]})
    );
    assert_eq!(&input[1..], legacy["input"].as_array().unwrap());
    assert_eq!(input[1]["content"][1]["type"], "input_image");
    assert_eq!(input[2]["encrypted_content"], "encrypted");
    assert_eq!(input[3]["type"], "function_call");
    assert_eq!(input[4]["type"], "function_call_output");
    history.messages.push(Message::new(
        MessageRole::User,
        MessageContent::Text("Continue".into()),
    ));
    let continuation = crate::openai_responses::openai_build_responses_body(
        history,
        &model,
        ResponsesInstructions::Developer,
    );
    assert_eq!(
        &continuation["input"].as_array().unwrap()[..input.len()],
        input
    );
    assert_eq!(
        continuation
            .to_string()
            .matches("Reusable guidance")
            .count(),
        1
    );
}

#[test]
fn absent_or_empty_guidance_does_not_duplicate_user_content() {
    let model = Model::new("openai", "gpt-6.2-sol");
    let mut history = data();
    history.messages.remove(0);
    let body = crate::openai_responses::openai_build_responses_body(
        history,
        &model,
        ResponsesInstructions::Developer,
    );
    assert!(body.get("instructions").is_none());
    assert_eq!(body["input"].as_array().unwrap().len(), 1);
    assert_eq!(body["input"][0]["role"], "user");
    let mut history = data();
    history.messages[0].content = MessageContent::Text(String::new());
    let body = crate::openai_responses::openai_build_responses_body(
        history,
        &model,
        ResponsesInstructions::Developer,
    );
    assert_eq!(body["input"][0]["content"][0]["text"], "");
    assert_eq!(body["input"][1]["role"], "user");
}
