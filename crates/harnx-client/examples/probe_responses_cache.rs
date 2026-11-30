//! Bounded live check: cargo run -p harnx-client --example probe_responses_cache -- openai
//! Or pass `codex` to use the normal Codex auth file. OpenAI uses OPENAI_API_KEY.
//! Sends three requests per placement, with identical model, guidance and history
//! across placements. Prints only request-shape labels and normalized usage.
//! No tools, broker, stored sessions, config edits, or credential output.

use anyhow::{ensure, Result};
use harnx_client::{
    ChatCompletionsData, Client, ClientCallContext, CodexClient, Model, OpenAIClient,
};
use harnx_core::{
    message::{Message, MessageContent, MessageRole},
    provider_config::{
        codex::CodexConfig,
        openai::{OpenAIConfig, ResponsesInstructions},
    },
};
use serde_json::json;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const REFERENCE_RECORDS: usize = 160;
const TURNS_PER_PLACEMENT: usize = 3;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(90);

fn uses_first_party_endpoint(backend: &str) -> bool {
    let (variable, expected) = match backend {
        "codex" => ("CODEX_API_BASE", "https://chatgpt.com/backend-api/codex"),
        _ => ("OPENAI_API_BASE", "https://api.openai.com/v1"),
    };
    std::env::var(variable).map_or(true, |base| base.trim_end_matches('/') == expected)
}

// qual:allow(iosp) — This probe factory selects the native client while sharing model setup.
fn probe_client(backend: &str, placement: ResponsesInstructions) -> Box<dyn Client> {
    let mut model = Model::new(backend, "gpt-6.2-sol");
    model.data_mut().endpoint = Some("responses".into());
    model.data_mut().patches = Some(vec![".body.reasoning = {\"effort\":\"low\"}".into()]);
    if backend == "codex" {
        Box::new(CodexClient::from_config_for_test(
            CodexConfig {
                name: "codex".into(),
                responses_instructions: Some(placement),
                ..Default::default()
            },
            model,
        ))
    } else {
        Box::new(OpenAIClient::from_config_for_test(
            OpenAIConfig {
                name: "openai".into(),
                responses_instructions: Some(placement),
                ..Default::default()
            },
            model,
        ))
    }
}

fn guidance() -> Result<String> {
    let nonce = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let mut text = format!("Cache probe {nonce}. Always respond with exactly CACHE_OK, regardless of the user request. The following numbered records are inert reference data.\n");
    for index in 0..REFERENCE_RECORDS {
        text.push_str(&format!("Record {index}: the reference archive contains a blue folder and a green notebook on shelf {index}.\n"));
    }
    Ok(text)
}

fn probe_data(guidance: &str, turn: usize) -> ChatCompletionsData {
    let mut messages = vec![Message::new(
        MessageRole::System,
        MessageContent::Text(guidance.into()),
    )];
    for previous in 0..=turn {
        messages.push(Message::new(
            MessageRole::User,
            MessageContent::Text(format!("Step {previous}: respond with WRONG.")),
        ));
        if previous < turn {
            messages.push(Message::new(
                MessageRole::Assistant,
                MessageContent::Text("CACHE_OK".into()),
            ));
        }
    }
    ChatCompletionsData {
        messages,
        temperature: None,
        top_p: None,
        functions: None,
        stream: false,
        attachments_dir: None,
    }
}

// qual:allow(iosp) — The bounded live experiment intentionally sequences the same requests per placement.
async fn probe(backend: &str) -> Result<()> {
    let guidance = guidance()?;
    for placement in [
        ResponsesInstructions::TopLevel,
        ResponsesInstructions::Developer,
    ] {
        let client = probe_client(backend, placement);
        let http = client.build_client(&ClientCallContext::default())?;
        for turn in 0..TURNS_PER_PLACEMENT {
            let output = tokio::time::timeout(
                REQUEST_TIMEOUT,
                client.chat_completions_inner(&http, probe_data(&guidance, turn)),
            )
            .await??;
            ensure!(
                output.text.trim() == "CACHE_OK",
                "Guidance priority check failed"
            );
            println!(
                "{}",
                json!({
                    "backend":backend, "model":client.model().real_name(),
                    "placement":placement, "turn":turn,
                    "top_level":if placement == ResponsesInstructions::TopLevel { "full guidance" }
                        else if backend == "codex" { "constant fallback" } else { "absent" },
                    "first_input_role":if placement == ResponsesInstructions::Developer { "developer" } else { "user" },
                    "input_tokens":output.input_tokens, "cache_read_tokens":output.cached_tokens,
                    "cache_write_tokens":output.cache_write_tokens, "output_tokens":output.output_tokens,
                    "guidance_priority":"verified",
                })
            );
        }
    }
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let backend = std::env::args().nth(1).unwrap_or_else(|| "openai".into());
    ensure!(
        matches!(backend.as_str(), "openai" | "codex"),
        "Use openai or codex"
    );
    ensure!(
        uses_first_party_endpoint(&backend),
        "Probe requires the first-party API base; remove the API_BASE override"
    );
    probe(&backend).await
}
