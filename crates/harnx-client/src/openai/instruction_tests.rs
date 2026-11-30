use super::*;
use harnx_core::provider_config::openai::{OpenAIConfig, ResponsesInstructions};

#[test]
fn responses_instruction_compatibility_by_endpoint_and_override() {
    for (base, configured, developer) in [
        (None, None, true),
        (Some("https://api.openai.com/v1/"), None, true),
        (Some("https://proxy.example/v1"), None, false),
        (Some("https://api.openai.com.evil/v1"), None, false),
        (None, Some(ResponsesInstructions::TopLevel), false),
        (
            Some("https://proxy.example/v1"),
            Some(ResponsesInstructions::Developer),
            true,
        ),
    ] {
        let mut model = Model::new("renamed-openai", "alias:high");
        model.data_mut().real_name = Some("gpt-6.2-sol".into());
        model.data_mut().endpoint = Some("responses".into());
        let client = OpenAIClient::from_config_for_test(
            OpenAIConfig {
                name: "renamed-openai".into(),
                api_key: Some("test".into()),
                api_base: base.map(str::to_string),
                responses_instructions: configured,
                ..Default::default()
            },
            model,
        );
        let request = prepare_chat_completions(
            &client,
            crate::openai_responses::instructions::tests::data(),
        )
        .unwrap();
        assert_eq!(request.body["input"][0]["role"] == "developer", developer);
        if developer {
            assert!(request.body.get("instructions").is_none());
        } else {
            assert_eq!(request.body["instructions"], "Reusable guidance");
        }
    }
}

#[test]
fn developer_setting_does_not_change_chat_completions() {
    let client = OpenAIClient::from_config_for_test(
        OpenAIConfig {
            name: "test".into(),
            api_key: Some("test".into()),
            responses_instructions: Some(ResponsesInstructions::Developer),
            ..Default::default()
        },
        Model::new("test", "gpt-4o"),
    );
    let request = prepare_chat_completions(
        &client,
        crate::openai_responses::instructions::tests::data(),
    )
    .unwrap();
    assert!(request.url.ends_with("/chat/completions"));
    assert!(request.body.get("input").is_none());
    assert_eq!(request.body["messages"][0]["role"], "system");
}
