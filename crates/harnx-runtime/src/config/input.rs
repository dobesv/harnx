mod request_context;

use super::*;

use crate::client::{
    init_client, patch_messages, ChatCompletionsData, Client, Message, MessageContent, MessageRole,
    Model,
};
use crate::utils::{create_abort_signal, is_loader_protocol, AbortSignal};

pub use harnx_core::input::{resolve_data_url, Input};

use anyhow::{bail, Context, Result};
use indexmap::IndexSet;
use std::{collections::HashMap, fs::File, io::Read};

const IMAGE_EXTS: [&str; 5] = ["png", "jpeg", "jpg", "webp", "gif"];

/// Build an input from prompt text. Naming an `agent` makes the input that
/// agent's alone: it neither reads nor saves the active session.
pub fn from_str(config: &GlobalConfig, text: &str, agent: Option<Agent>) -> Input {
    let (agent, with_session, with_agent) = resolve_agent(&config.read(), agent);
    let mut input = Input::new(
        text.to_string(),
        (text.to_string(), vec![]),
        agent.into_config(),
    );
    input.with_session = with_session;
    input.with_agent = with_agent;
    input
}

pub async fn from_files(
    config: &GlobalConfig,
    raw_text: &str,
    paths: Vec<String>,
    agent: Option<Agent>,
) -> Result<Input> {
    let loaders = config.read().document_loaders.clone();
    let (raw_paths, local_paths, remote_urls, external_cmds, protocol_paths, with_last_reply) =
        resolve_paths(&loaders, paths)?;
    let mut last_reply = None;
    let (documents, medias, data_urls) = load_documents(
        &loaders,
        local_paths,
        remote_urls,
        external_cmds,
        protocol_paths,
    )
    .await
    .context("Failed to load files")?;
    let mut texts = vec![];
    if !raw_text.is_empty() {
        texts.push(raw_text.to_string());
    };
    if with_last_reply {
        if let Some(LastMessage { input, output, .. }) = config.read().last_message.as_ref() {
            if !output.is_empty() {
                last_reply = Some(output.clone())
            } else if let Some(v) = input.last_reply.as_ref() {
                last_reply = Some(v.clone());
            }
            if let Some(v) = last_reply.clone() {
                texts.push(format!("\n{v}"));
            }
        }
        if last_reply.is_none() && documents.is_empty() && medias.is_empty() {
            bail!("No last reply found");
        }
    }
    let documents_len = documents.len();
    for (kind, path, contents) in documents {
        if documents_len == 1 && raw_text.is_empty() {
            texts.push(format!("\n{contents}"));
        } else {
            texts.push(format!(
                "\n============ {kind}: {path} ============\n{contents}"
            ));
        }
    }
    let (agent, with_session, with_agent) = resolve_agent(&config.read(), agent);
    let mut input = Input::new(
        texts.join("\n"),
        (raw_text.to_string(), raw_paths),
        agent.into_config(),
    );
    input.last_reply = last_reply;
    input.medias = medias;
    input.data_urls = data_urls;
    input.with_session = with_session;
    input.with_agent = with_agent;
    Ok(input)
}

pub async fn from_files_with_spinner(
    config: &GlobalConfig,
    raw_text: &str,
    paths: Vec<String>,
    agent: Option<Agent>,
    abort_signal: AbortSignal,
) -> Result<Input> {
    abortable_run_with_spinner(
        from_files(config, raw_text, paths, agent),
        "Loading files",
        abort_signal,
    )
    .await
}

pub fn stream(input: &Input, config: &GlobalConfig) -> bool {
    config.read().stream && !input.agent().model().no_stream()
}

pub fn set_regenerate(input: &mut Input, config: &GlobalConfig) {
    // Refresh from the tool-selection resolution so a regenerated turn keeps
    // the active session's `bash_tools` override.
    let agent = config.read().tool_selection_agent();
    if agent.name() == input.agent().name() {
        input.agent = agent.into_config();
    }
    input.regenerate = true;
    input.tool_calls = None;
}

pub async fn use_embeddings(
    input: &mut Input,
    config: &GlobalConfig,
    abort_signal: AbortSignal,
) -> Result<()> {
    if input.raw_text().is_empty() {
        return Ok(());
    }
    let rag = config.read().rag.clone();
    if let Some(rag) = rag {
        let result = Config::search_rag(config, &rag, input.raw_text(), abort_signal).await?;
        input.set_patched_text(Some(result));
        input.rag_name = Some(rag.name().to_string());
    }
    Ok(())
}

pub fn create_client(input: &Input, config: &GlobalConfig) -> Result<Box<dyn Client>> {
    init_client(&config.read().clients, input.agent().model())
}

/// Fetch chat text with retry and model fallback support.
/// Uses the agent's configured fallback models if the primary model fails.
pub async fn fetch_chat_text(input: &mut Input, config: &GlobalConfig) -> Result<String> {
    let abort_signal = create_abort_signal();
    let (text, _, _, _) =
        crate::client::retry::call_with_retry_and_fallback(input, config, abort_signal).await?;
    let text = strip_think_tag(&text).to_string();
    Ok(text)
}

pub fn prepare_completion_data(
    input: &mut Input,
    config: &GlobalConfig,
    model: &Model,
    stream: bool,
    client: &dyn Client,
) -> Result<ChatCompletionsData> {
    let functions = config.read().select_tools(input.agent());
    // Preserve an explicitly empty completion catalog: None means this input
    // hasn't prepared a completion yet (for example after HITL resume).
    input.resolved_tools = Some(functions.clone().unwrap_or_default());
    let functions = functions.map(|tools| harnx_core::tool_prompt::model_tools(&tools));
    let mut messages = build_messages(input, config)?;
    compatibility::guard_images(model, &messages)?;
    patch_messages(&mut messages, model);
    compatibility::guard_request_size(
        model,
        &messages,
        functions.as_deref().unwrap_or_default(),
        session_of(input, &config.read().session)
            .and_then(|session| session.context_tokens.as_ref()),
    )?;
    let (temperature, top_p) = (input.agent().temperature(), input.agent().top_p());

    let attachments_dir = if client.expands_attachments_internally() {
        config
            .read()
            .session
            .as_ref()
            .and_then(super::session_externalize::attachments_dir)
    } else {
        if let Some(session) = config.read().session.as_ref() {
            crate::config::session::expand_message_attachments(session, &mut messages);
        }
        None
    };

    Ok(ChatCompletionsData {
        messages,
        temperature,
        top_p,
        functions,
        stream,
        attachments_dir,
    })
}

mod compatibility;

pub fn build_messages(input: &Input, config: &GlobalConfig) -> Result<Vec<Message>> {
    let guard = config.read();
    let session = session_of(input, &guard.session);
    let with_session = session.is_some();
    let mut messages = if let Some(session) = session {
        let list_results = lists_earlier_results(input, &guard);
        crate::config::session::build_request_messages(session, input, list_results)?
    } else {
        input.agent().build_messages(input)?
    };
    drop(guard);
    request_context::append(input, &mut messages, with_session);
    strip_user_surfaces(&mut messages);
    Ok(messages)
}

/// Whether the request lists the large tool results compaction removed, and
/// if so whether the agent has the tool that reads one back. The answer has
/// to be the same for every request of a turn, or the list's wording would
/// change and break the provider's prompt cache.
fn lists_earlier_results(input: &Input, config: &Config) -> Option<bool> {
    let detection = config
        .loop_detection
        .resolve(input.agent().loop_detection());
    if !detection.repeated_results {
        return None;
    }
    let has_history_tool = |tools: &[ToolDeclaration]| {
        tools
            .iter()
            .any(|tool| tool.name == crate::session_history::TOOL_NAME)
    };
    Some(match &input.resolved_tools {
        Some(tools) => has_history_tool(tools),
        None => config
            .select_tools(input.agent())
            .is_some_and(|tools| has_history_tool(&tools)),
    })
}

/// User-audience A2UI surfaces ride tool results for durability and frontends
/// (plan T5.1); the model must never see them. The session message content
/// keeps them for re-logging, so the model-input boundary removes them here.
fn strip_user_surfaces(messages: &mut [Message]) {
    for message in messages {
        if let MessageContent::ToolCalls(calls) = &mut message.content {
            for result in &mut calls.tool_results {
                result.user_surfaces = Vec::new();
            }
        }
    }
}

pub fn echo_messages(input: &mut Input, config: &GlobalConfig) -> anyhow::Result<String> {
    let functions = config.read().select_tools(input.agent());
    input.resolved_tools = Some(functions.unwrap_or_default());
    if let Some(session) = session_of(input, &config.read().session) {
        Ok(crate::config::session::echo_messages(session, input))
    } else {
        input.agent().echo_messages(input)
    }
}

/// Returns the session to use for this input, if any. Replaces the
/// previous `Input::session(&self, &Option<Session>)` method — kept in
/// harnx because `Session` is a harnx-only type.
pub fn session_of<'a>(input: &Input, session: &'a Option<Session>) -> Option<&'a Session> {
    if input.with_session() {
        session.as_ref()
    } else {
        None
    }
}

pub fn set_agent(input: &mut Input, config: &GlobalConfig, agent: AgentConfig) {
    input.with_agent = !agent.name().trim().is_empty();
    input.with_session = input.with_session || config.read().session.is_some();
    input.inject_system_prompt = true;
    input.agent = agent;
}

fn resolve_agent(config: &Config, agent: Option<Agent>) -> (Agent, bool, bool) {
    match agent {
        Some(v) => (v, false, false),
        None => (
            // The session's `bash_tools` override must ride along on the
            // input agent so tool selection (`select_tools(input.agent())`)
            // sees it; separately-built inputs (compaction summarizer) keep
            // their own selectors.
            config.tool_selection_agent(),
            config.session.is_some(),
            config.agent.is_some(),
        ),
    }
}

type ResolvePathsOutput = (
    Vec<String>,
    Vec<String>,
    Vec<String>,
    Vec<String>,
    Vec<String>,
    bool,
);

fn resolve_paths(
    loaders: &HashMap<String, String>,
    paths: Vec<String>,
) -> Result<ResolvePathsOutput> {
    let mut raw_paths = IndexSet::new();
    let mut local_paths = IndexSet::new();
    let mut remote_urls = IndexSet::new();
    let mut external_cmds = IndexSet::new();
    let mut protocol_paths = IndexSet::new();
    let mut with_last_reply = false;
    for path in paths {
        if path == "%%" {
            with_last_reply = true;
            raw_paths.insert(path);
        } else if path.starts_with('`') && path.len() > 2 && path.ends_with('`') {
            external_cmds.insert(path[1..path.len() - 1].to_string());
            raw_paths.insert(path);
        } else if is_url(&path) {
            if path.strip_suffix("**").is_some() {
                bail!("Invalid website '{path}'");
            }
            remote_urls.insert(path.clone());
            raw_paths.insert(path);
        } else if is_loader_protocol(loaders, &path) {
            protocol_paths.insert(path.clone());
            raw_paths.insert(path);
        } else {
            let resolved_path = resolve_home_dir(&path);
            let absolute_path = to_absolute_path(&resolved_path)
                .with_context(|| format!("Invalid path '{path}'"))?;
            local_paths.insert(resolved_path);
            raw_paths.insert(absolute_path);
        }
    }
    Ok((
        raw_paths.into_iter().collect(),
        local_paths.into_iter().collect(),
        remote_urls.into_iter().collect(),
        external_cmds.into_iter().collect(),
        protocol_paths.into_iter().collect(),
        with_last_reply,
    ))
}

async fn load_documents(
    loaders: &HashMap<String, String>,
    local_paths: Vec<String>,
    remote_urls: Vec<String>,
    external_cmds: Vec<String>,
    protocol_paths: Vec<String>,
) -> Result<(
    Vec<(&'static str, String, String)>,
    Vec<String>,
    HashMap<String, String>,
)> {
    let mut files = vec![];
    let mut medias = vec![];
    let mut data_urls = HashMap::new();

    for cmd in external_cmds {
        let output = duct::cmd(&SHELL.cmd, &[&SHELL.arg, &cmd])
            .stderr_to_stdout()
            .unchecked()
            .read()
            .unwrap_or_else(|err| err.to_string());
        files.push(("CMD", cmd, output));
    }

    let local_files = expand_glob_paths(&local_paths, true).await?;
    for file_path in local_files {
        if is_image(&file_path) {
            let contents = read_media_to_data_url(&file_path)
                .with_context(|| format!("Unable to read media '{file_path}'"))?;
            data_urls.insert(sha256(&contents), file_path);
            medias.push(contents)
        } else {
            let document = load_file(loaders, &file_path)
                .await
                .with_context(|| format!("Unable to read file '{file_path}'"))?;
            files.push(("FILE", file_path, document.contents));
        }
    }

    for file_url in remote_urls {
        let (contents, extension) = fetch_with_loaders(loaders, &file_url, true)
            .await
            .with_context(|| format!("Failed to load url '{file_url}'"))?;
        if extension == MEDIA_URL_EXTENSION {
            data_urls.insert(sha256(&contents), file_url);
            medias.push(contents)
        } else {
            files.push(("URL", file_url, contents));
        }
    }

    for protocol_path in protocol_paths {
        let documents = load_protocol_path(loaders, &protocol_path)
            .with_context(|| format!("Failed to load from '{protocol_path}'"))?;
        files.extend(
            documents
                .into_iter()
                .map(|document| ("FROM", document.path, document.contents)),
        );
    }

    Ok((files, medias, data_urls))
}

/// Whether an attached file is sent to the model as an image, judged by extension.
pub fn is_image(path: &str) -> bool {
    get_patch_extension(path)
        .map(|v| IMAGE_EXTS.contains(&v.as_str()))
        .unwrap_or_default()
}

fn read_media_to_data_url(image_path: &str) -> Result<String> {
    let extension = get_patch_extension(image_path).unwrap_or_default();
    let mime_type = match extension.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        _ => bail!("Unexpected media type"),
    };
    let mut file = File::open(image_path)?;
    let mut buffer = Vec::new();
    file.read_to_end(&mut buffer)?;

    let encoded_image = base64_encode(buffer);
    let data_url = format!("data:{mime_type};base64,{encoded_image}");

    Ok(data_url)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ConfigLock;
    use crate::config::{session, Config, ConfigData, GlobalConfig};
    use crate::tool::{ToolCall, ToolResult};
    use serde_json::json;
    use std::sync::Arc;
    use tempfile::TempDir;

    #[test]
    fn a_transient_note_is_sent_last() {
        let config: GlobalConfig = Arc::new(ConfigLock::new(Config::default()));
        let mut input = from_str(&config, "hello", None);
        let plain = build_messages(&input, &config).unwrap();

        input.injected_user_text = Some("a queued message".into());
        input.transient_note = Some("[harnx] note".into());
        let messages = build_messages(&input, &config).unwrap();

        let added: Vec<(MessageRole, String)> = messages[plain.len()..]
            .iter()
            .map(|message| (message.role, message.content.to_text()))
            .collect();
        assert_eq!(
            added,
            [
                (MessageRole::User, "a queued message".to_string()),
                (MessageRole::User, "[harnx] note".to_string()),
            ]
        );
    }

    /// Regression test for the "continue replayed all Edits" bug.
    ///
    /// The agent loop saves each tool round to `session.messages` via
    /// `append_session_tool_calls` + `append_session_tool_results`, then
    /// calls `Input::merge_tool_results` to accumulate the same
    /// `(call, result)` pair onto `input.tool_calls`. On the next loop
    /// iteration, `build_messages` (this module) was appending
    /// `input.tool_calls` as an extra `Assistant(ToolCalls)` message —
    /// so the wire-format request contained the same tool round twice:
    /// once as a Tool message in `session.messages`, and once as the
    /// trailing assistant turn from `input.tool_calls`.
    ///
    /// As multi-round tool execution accumulated, the trailing duplicate
    /// grew round by round. The model, seeing a single assistant turn
    /// listing every prior tool call, generated narrations like
    /// "continue replayed all Edits in order".
    #[tokio::test]
    async fn build_messages_does_not_duplicate_tool_calls_when_session_has_them() {
        let _tmp = TempDir::new().unwrap();
        let mut config = Config {
            data: ConfigData {
                stream: false,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut sess = session::new(&config, "trace-repro", None).unwrap();
        session::attach_memory_log(&mut sess);
        config.session = Some(sess);
        let global_config: GlobalConfig = Arc::new(ConfigLock::new(config));

        let call = ToolCall::new(
            "Edit".to_string(),
            json!({"file_path": "/tmp/x", "old_string": "a", "new_string": "b"}),
            Some("toolu_round1".to_string()),
            None,
        );
        let result = ToolResult::new(
            call.clone(),
            json!({"content": [{"type": "text", "text": "edited"}]}),
        );

        let input = from_str(&global_config, "do the edit", None);
        global_config
            .write()
            .append_session_tool_calls(
                &input,
                "thinking out loud",
                None,
                std::slice::from_ref(&call),
            )
            .unwrap();
        let persistence = {
            global_config
                .write()
                .prepare_session_tool_results(std::slice::from_ref(&result))
                .unwrap()
        };
        persistence.persist().await;

        let merged =
            input.merge_tool_results("thinking out loud".to_string(), None, vec![result.clone()]);

        let messages = build_messages(&merged, &global_config).unwrap();

        let id = call.id.as_deref().unwrap();
        let hits = messages
            .iter()
            .filter(|msg| match &msg.content {
                MessageContent::ToolCalls(tc) => tc
                    .tool_results
                    .iter()
                    .any(|r| r.call.id.as_deref() == Some(id)),
                _ => false,
            })
            .count();

        assert_eq!(
            hits, 1,
            "tool call id {id} should appear in exactly one message; \
             duplication makes the wire request re-send the prior tool \
             round and triggers 'continue replayed all Edits' narrations \
             from the model. messages: {messages:#?}",
        );
    }

    #[test]
    fn echo_messages_records_empty_resolved_tools_when_no_tools_are_selected() {
        let mut agent = harnx_core::agent_config::AgentConfig::from_prompt("Prompt");
        agent.set_use_tools(Some(vec!["allowed_tool".into()]));
        let config: GlobalConfig = Arc::new(ConfigLock::new(Config {
            tools: harnx_core::tool::Tools::init_from_mcp(Some(vec![serde_json::from_value(
                json!({"name": "other_tool", "description": "", "parameters": {"type": "object"}}),
            )
            .unwrap()])),
            agent: Some(Agent::new(agent)),
            ..Config::default()
        }));
        let mut input = from_str(&config, "hello", None);
        assert!(input.resolved_tools.is_none());

        let echoed = echo_messages(&mut input, &config).unwrap();

        assert!(input.resolved_tools.as_ref().is_some_and(Vec::is_empty));
        assert!(echoed.contains("hello"), "{echoed}");
    }
}

#[cfg(test)]
#[path = "input/compaction_tests.rs"]
mod compaction_tests;
