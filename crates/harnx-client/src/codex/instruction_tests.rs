use super::*;
use harnx_core::provider_config::openai::ResponsesInstructions;

#[test]
fn subscription_instruction_compatibility_by_model_endpoint_and_override() {
    let creds = CodexCreds {
        access_token: "test".into(),
        account_id: None,
    };
    for (name, base, configured, developer) in [
        ("gpt-6.2-sol", None, None, true),
        ("gpt-6.2-astra", None, None, true),
        ("gpt-6.1-sol", None, None, false),
        ("gpt-6.2-sol", Some("https://proxy.example"), None, false),
        (
            "gpt-6.2-sol",
            None,
            Some(ResponsesInstructions::TopLevel),
            false,
        ),
        (
            "custom",
            Some("https://proxy.example"),
            Some(ResponsesInstructions::Developer),
            true,
        ),
    ] {
        let model = codex_model_with_responses_endpoint(&Model::new("codex", name));
        let body = build_codex_request(
            base,
            &model,
            &creds,
            crate::openai_responses::instructions::tests::data(),
            configured,
        )
        .unwrap()
        .body;
        assert_eq!(body["input"][0]["role"] == "developer", developer);
        assert_eq!(
            body["instructions"],
            if developer {
                "You are a helpful assistant."
            } else {
                "Reusable guidance"
            }
        );
        assert_eq!(body.to_string().matches("Reusable guidance").count(), 1);
        assert_eq!(body["stream"], true);
        assert_eq!(body["store"], false);
    }
}

#[test]
fn subscription_keeps_nonempty_fallback_without_system_guidance() {
    let creds = CodexCreds {
        access_token: "test".into(),
        account_id: None,
    };
    let model = codex_model_with_responses_endpoint(&Model::new("codex", "gpt-6.2-sol"));
    for empty_system in [false, true] {
        let mut data = crate::openai_responses::instructions::tests::data();
        if empty_system {
            data.messages[0].content = MessageContent::Text(String::new());
        } else {
            data.messages.remove(0);
        }
        let body = build_codex_request(None, &model, &creds, data, None)
            .unwrap()
            .body;
        assert_eq!(body["instructions"], "You are a helpful assistant.");
        assert_eq!(
            body["input"].as_array().unwrap().last().unwrap()["role"],
            "user"
        );
    }
}
