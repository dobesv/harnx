pub mod agent;
mod agent_ops_split;
mod attachments;
mod bash_declaration;
mod compaction;
mod completion_split;
pub(crate) mod context_size_notice;
mod env_identity;
mod env_split;
mod event_hooks;
pub mod input;
mod loader_split;
pub mod lock;
mod macros_split;
mod middleware;
mod nats_split;
mod patches_split;
mod paths_split;
mod persistence_split;
mod rag_split;
pub mod remote_session_ops;
mod run_limits_resolver;
pub mod script_tools;
mod servers_split;
pub mod session;
pub(crate) mod session_externalize;
mod session_format;
pub mod session_meta;
pub(crate) mod session_ops_compaction;
mod session_ops_core;
mod session_ops_split;
pub mod session_ops_title;
pub(crate) mod session_persistence;
pub(crate) mod session_timing;
pub(crate) mod session_tool_results;
mod settings_split;
mod shared_nats_clients;
mod tool_selection;
pub(crate) use tool_selection::{is_bash_inner_tool_allowed, selector_matcher};
mod tool_servers_split;

pub(crate) use self::bash_declaration::{
    synthesize_bash_declaration, synthesized_bash_inner_tools, BASH_TOOL_NAME,
};
pub(crate) use self::compaction::is_turn_prompt;
pub use self::env_split::load_env_file;
pub use self::event_hooks::{ResolvedEventHook, ResolvedEventHooks};
pub use self::macros_split::macro_execute;
pub use self::nats_split::{
    nats_routing_from_env, resolve_local_nats_server_config, NatsRouting, NatsServerConfig,
};
pub use self::paths_split::SessionAttachmentPath;
pub use self::shared_nats_clients::share_nats_clients;
pub use self::tool_servers_split::{ToolServerConfig, ToolServerLinger};

// Re-export for test access to classify_compaction_error
pub use self::session_ops_compaction::classify_compaction_error;

/// Reserved cluster identity for the auto-managed shared local NATS broker.
///
/// Dynamic resolution always wins for this key, so a user-provided
/// `nats_servers/__local__.yaml` can never shadow the local broker.
pub const LOCAL_CLUSTER_KEY: &str = "__local__";
/// Worker handoff variable containing shared local NATS broker URL.
pub const HARNX_NATS_URL_ENV: &str = "HARNX_NATS_URL";
/// Worker handoff variable containing shared local NATS authentication token.
pub const HARNX_NATS_TOKEN_ENV: &str = "HARNX_NATS_TOKEN";
/// Front-end routing role selecting a configured NATS cluster by name.
pub const HARNX_NATS_SERVER_ENV: &str = "HARNX_NATS_SERVER";
/// Worker handoff variable containing the JetStream replica count for buckets
/// harnx creates on the shared local cluster. Only meaningful when a complete
/// environment handoff (see `resolve_local_nats_server_config`) points that
/// cluster at a real multi-node deployment; absent otherwise.
///
/// Re-exported from `harnx-nats-common` rather than declared here so this and
/// `NatsEndpoint::from_env`'s copy can never drift to different names or
/// different parsing.
pub use harnx_nats_common::connect::HARNX_NATS_REPLICAS_ENV;
/// Default JetStream replica count for buckets harnx creates that aren't
/// wired to a cluster's configured `replicas` (currently `harnx_leases` and
/// `harnx_sessions`; see `nats_lease` and `nats_session_metadata`). Shared here,
/// rather than declared separately in each module, so it can't drift the way
/// two same-named-but-different constants would.
pub const DEFAULT_BUCKET_REPLICAS: usize = 1;
/// Overrides discovery of the `harnx-worker` binary a front-end spawns for the
/// shared local cluster. Useful when the worker is not installed next to the
/// front-end, and for tests that build both into a scratch directory.
pub const HARNX_WORKER_BIN_ENV: &str = "HARNX_WORKER_BIN";
pub use self::session_format::{
    dump_entries_jsonl, dump_entries_yaml, jsonl_line, load_session_for_render,
    parse_session_inspection_args, render_metadata_json, render_metadata_yaml,
    resolve_session_agent, session_metadata_for_agent, yaml_doc, SessionFormat,
    SessionInspectionCommand,
};

pub use self::agent::TEMP_AGENT_NAME;
pub use self::agent::{
    apply_package_agent_transforms, complete_agent_variables, list_agents, list_assistant_agents,
    list_assistant_agents_for_display, render_agent_dump, Agent, AgentConfig, AgentVariables,
};
pub use self::agent_ops_split::AgentRoute;
pub(crate) use self::attachments::attachment_marker;
pub use self::attachments::{write_attachment, Base64Encoder};
pub(crate) use self::env_split::{classify_env_line, EnvLine};
pub use self::input::Input;
pub(crate) use self::patches_split::apply_client_patch;
use self::patches_split::package_dir_name;
pub(crate) use self::patches_split::server_display_name;
use self::session::Session;
pub use self::session_meta::{
    find_matching_session, matching_sessions_newest_first, session_matches_context,
    session_recency_key, sort_sessions_for_picker, sort_sessions_for_picker_with_context,
    PickerMatchMode, PickerQueryContext, SessionMeta,
};
pub use harnx_core::attachments::{
    expand_passthrough_reference, read_attachment, AttachmentRefCache, CachedRef,
    ExpandedAttachment, CID_PREFIX,
};
pub use harnx_core::last_message::LastMessage;
#[allow(unused_imports)]
pub use harnx_core::macros::{Macro, MacroVariable};
pub use harnx_core::model::ModelsOverride;
pub use harnx_core::path::ensure_parent_exists;
pub use harnx_core::working_mode::WorkingMode;

use harnx_core::config_data::ConfigData;
use harnx_core::config_paths as paths;
use harnx_core::session::SessionLogEntry;

use crate::client::{
    create_client_config, list_client_types, list_models, ClientConfig, Model, ModelType,
    ProviderModels, OPENAI_COMPATIBLE_PROVIDERS,
};
use crate::commands::{run_command, split_args_text};
use crate::tool::{ToolDeclaration, ToolResult, Tools};
use crate::tool_selector::{is_glob, ToolSelector};
use crate::utils::*;
use harnx_core::hooks::HooksConfig;
use harnx_rag::Rag;
use harnx_render::{MarkdownRender, RenderOptions};

use anyhow::{anyhow, bail, Context, Result};
use indexmap::IndexMap;
use inquire::{list_option::ListOption, validator::Validation, Confirm, MultiSelect, Select, Text};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::{
    env,
    fs::{read_dir, read_to_string, remove_dir_all, remove_file},
    path::{Path, PathBuf},
    process,
    sync::{Arc, OnceLock},
};
use syntect::highlighting::ThemeSet;
use terminal_colorsaurus::{theme_mode, QueryOptions, ThemeMode};

pub use harnx_rag::TEMP_RAG_NAME;

const SERVE_ADDR: &str = "127.0.0.1:8000";
const SERVE_ATTACHMENT_ADDR: &str = "127.0.0.1:8001";

/// The address the attachment origin listens on: `serve_attachment_addr`, or
/// `127.0.0.1:8001` when it is unset or blank.
pub fn serve_attachment_addr(data: &ConfigData) -> String {
    data.serve_attachment_addr
        .as_deref()
        .map(str::trim)
        .filter(|addr| !addr.is_empty())
        .unwrap_or(SERVE_ATTACHMENT_ADDR)
        .into()
}

const SYNC_MODELS_URL: &str =
    "https://raw.githubusercontent.com/dobesv/harnx/refs/heads/main/models.yaml";

const RAG_TEMPLATE: &str = r#"Answer the query based on the context while respecting the rules. (user query, some textual context and rules, all inside xml tags)

<context>
__CONTEXT__
</context>

<rules>
- If you don't know, just say so.
- If you are not sure, ask for clarification.
- Answer in the same language as the user query.
- If the context appears unreadable or of poor quality, tell the user then answer as best as you can.
- If the answer is not in the context but you think you know the answer, explain that to the user then answer with your own knowledge.
- Answer directly and without using xml tags.
</rules>

<user_query>
__INPUT__
</user_query>"#;

static EDITOR: OnceLock<Option<String>> = OnceLock::new();

use harnx_core::agent_config::{normalize_toolset_value, split_tool_selectors, ToolsetValue};

fn parse_toolsets_json(value: &str) -> serde_json::Result<IndexMap<String, Vec<String>>> {
    let values = serde_json::from_str::<IndexMap<String, ToolsetValue>>(value)?;
    Ok(values
        .into_iter()
        .map(|(key, value)| (key, normalize_toolset_value(value)))
        .collect())
}

pub(crate) struct SessionSaveRequest<'a> {
    input: Input,
    output: &'a str,
    thought: Option<&'a str>,
}

impl<'a> SessionSaveRequest<'a> {
    pub(crate) fn new(input: &Input, output: &'a str, thought: Option<&'a str>) -> Self {
        let mut input = input.clone();
        input.clear_patch();
        Self {
            input,
            output,
            thought,
        }
    }
}

/// A built-in tool's name and the function that declares it.
type BuiltinTool = (&'static str, fn() -> ToolDeclaration);

/// The built-in tools the runtime answers itself, which an agent gets only by
/// naming them in `use_tools` or selecting everything with `*`.
const BUILTIN_TOOLS: [BuiltinTool; 4] = [
    (
        crate::session_history::TOOL_NAME,
        crate::session_history::tool_declaration,
    ),
    (
        crate::session_meta_tool::READ_TOOL_NAME,
        crate::session_meta_tool::read_tool_declaration,
    ),
    (
        crate::session_meta_tool::WRITE_TOOL_NAME,
        crate::session_meta_tool::write_tool_declaration,
    ),
    (
        crate::session_compact_tool::TOOL_NAME,
        crate::session_compact_tool::tool_declaration,
    ),
];

/// Names of the built-in tools, which need no tool server.
pub(crate) fn builtin_tool_names() -> impl Iterator<Item = &'static str> {
    BUILTIN_TOOLS.iter().map(|(name, _)| *name)
}

fn builtin_tool_declarations(selectors: &[String]) -> Vec<ToolDeclaration> {
    let selected = |name: &str| {
        selectors
            .iter()
            .map(|selector| selector.trim())
            .any(|selector| selector == name || selector == "*")
    };
    BUILTIN_TOOLS
        .iter()
        .filter(|(name, _)| selected(name))
        .map(|(_, declaration)| declaration())
        .collect()
}

/// Declaration of a built-in tool by exact name, when `name` is one of the
/// in-process built-ins ([`BUILTIN_TOOLS`]). These are the tools the fixed
/// providers in `tool::build_tool_providers` answer without a tool server,
/// so a context built the ordinary way can dispatch them.
pub(crate) fn builtin_tool_declaration(name: &str) -> Option<ToolDeclaration> {
    BUILTIN_TOOLS
        .iter()
        .find(|(builtin, _)| *builtin == name)
        .map(|(_, declaration)| declaration())
}

/// Compile a `use_tools` entry for matching against tool names, with `*`
/// stopping at `/`. A malformed glob matches nothing (graceful degradation).
fn tool_name_selector(selector: &str) -> ToolSelector {
    ToolSelector::new(selector, true)
}

fn selector_literal_prefix(selector: &str) -> &str {
    selector
        .find(['*', '?', '{', '[', ']', '}'])
        .map_or(selector, |idx| &selector[..idx])
}

pub(crate) fn selector_could_match_server(selector: &str, server_name: &str) -> bool {
    if selector == "*" {
        return true;
    }

    let server_prefix = if server_name.is_empty() {
        String::new()
    } else {
        format!("{server_name}_")
    };
    let sanitized_selector = harnx_core::package_namespace::sanitize_for_tool_name(selector);
    let sanitized_server_prefix = if sanitized_selector.is_empty() {
        String::new()
    } else {
        format!("{sanitized_selector}_")
    };

    if !selector.contains(['*', '?', '{', '[', ']', '}']) {
        return selector.starts_with(&server_prefix)
            || sanitized_selector.starts_with(&server_prefix)
            || (!server_prefix.is_empty() && server_prefix.starts_with(&sanitized_server_prefix));
    }

    let literal_prefix = selector_literal_prefix(selector);
    let sanitized_literal_prefix = selector_literal_prefix(&sanitized_selector);
    server_prefix.starts_with(literal_prefix)
        || literal_prefix.starts_with(&server_prefix)
        || server_prefix.starts_with(sanitized_literal_prefix)
        || sanitized_literal_prefix.starts_with(&server_prefix)
}

/// Build handoff tool description for `agent_name`, appending catalog
/// description verbatim when one is provided; falls back to generic
/// handoff text when `catalog_description` is `None`.
fn handoff_description(agent_name: &str, catalog_description: Option<&str>) -> String {
    let fallback = format!(
        "Finish the current agent session and hand off to the '{agent_name}' agent. Omit `session_id` (or pass an empty value) to create a generated target session. Pass an unused ID to create that exact target session, or the exact ID of an existing session owned by this target to continue its transcript. Do not invent a session ID when you want a generated session. Include enough context in `prompt` for a new session."
    );
    // Keep handoff semantics first, then append catalog description verbatim.
    // Format: "<existing handoff sentence> — <catalog description>".
    match catalog_description {
        Some(description) => format!("{fallback} — {description}"),
        None => fallback,
    }
}

/// The handoff tool for an agent whose handoff display name is
/// `display_name` ([`harnx_core::package_namespace::handoff_display_name`]).
pub(crate) fn handoff_tool_name(display_name: &str) -> String {
    format!("{display_name}_session_handoff")
}

fn handoff_tool_declarations_for_agents(
    active_pkg: Option<&str>,
) -> (Vec<ToolDeclaration>, HashMap<String, String>) {
    let remote_descriptions = Config::remote_agent_description_map();
    let agent_names = crate::config::agent::list_agents();
    let local_descriptions = Config::local_agent_description_map(agent_names.iter().cloned());
    let mut handoff_targets = HashMap::new();
    let declarations = agent_names.into_iter().map(|agent_name| {
            let display_name =
                harnx_core::package_namespace::handoff_display_name(&agent_name, active_pkg);
            handoff_targets.insert(display_name.clone(), agent_name.clone());
            let name = handoff_tool_name(&display_name);

            let parameters = crate::tool::JsonSchema::new(serde_json::json!({
                "type": "object",
                "properties": {
                    "prompt": {
                        "type": "string",
                        "description": "The new prompt to start the target agent session with.",
                    },
                    "session_id": {
                        "type": "string",
                        "description": "Optional target session ID. Omit it (or pass an empty value) to create a generated session; pass an unused ID to create that exact session; or pass the exact ID of an existing session owned by the target agent to continue its transcript. Do not invent an ID when you want a generated session.",
                    },
                },
                "required": ["prompt"],
            }));
            let catalog_description = remote_descriptions
                .get(&agent_name)
                .and_then(|description| description.as_deref())
                .or_else(|| {
                    local_descriptions
                        .get(&agent_name)
                        .and_then(|description| description.as_deref())
                });

            ToolDeclaration {
                coalesce: None,
                prompt: None,
                name,
                description: handoff_description(&agent_name, catalog_description),
                parameters,
                mcp_tool_name: None,
                mcp_server_name: None,
                call_template: None,
                result_template: None,
                idempotent_hint: None,
                read_only_hint: None,
                kind: None,
            }
        })
        .collect();

    (declarations, handoff_targets)
}

pub struct Config {
    pub run_context: Option<crate::nats_session_metadata::RunLimitsRecord>,
    /// One active invocation's committed timing progress and pending append.
    #[doc(hidden)]
    pub timing_run: Option<session_timing::TimingRun>,
    pub data: ConfigData,

    // Server-config vectors (types live in dependent crates — stay here,
    // not in ConfigData, to avoid reverse deps from harnx-core).
    pub clients: Vec<ClientConfig>,
    pub nats_servers: Vec<NatsServerConfig>,
    pub tool_servers: Vec<ToolServerConfig>,
    /// Immutable definitions and compiled validators from global config and packages.
    pub script_tool_catalog: script_tools::ScriptToolCatalog,

    // Runtime state — unchanged from pre-A2:
    pub model_cooldowns: std::sync::Arc<parking_lot::Mutex<crate::client::retry::ModelCooldownMap>>,
    pub macro_flag: bool,
    pub info_flag: bool,
    pub show_sequence_numbers: bool,
    pub show_timestamps: bool,
    pub agent_variables: Option<AgentVariables>,

    pub model: Model,
    pub tools: Tools,
    #[doc(hidden)]
    pub nats_tool_declarations: Arc<parking_lot::RwLock<Vec<ToolDeclaration>>>,
    /// Every name the last refreshed NATS provider routes — agent-visible
    /// names and the raw aliases kept through the naming transition. The
    /// config-level script-tool collision view uses these names: raw
    /// aliases never appear in a declaration list, but the model-visible
    /// tool list must not advertise a script tool whose name the provider
    /// serves. Not an advertisement set — collision exclusion only.
    #[doc(hidden)]
    pub nats_served_tool_names: Arc<parking_lot::RwLock<std::collections::HashSet<String>>>,
    pub working_mode: WorkingMode,
    pub last_message: Option<LastMessage>,

    pub session: Option<Session>,
    pub maintenance_abort: Option<crate::utils::AbortSignal>,
    pub rag: Option<Arc<Rag>>,
    pub agent: Option<Agent>,
    /// Agent and cluster when the active agent ref names one
    /// (`agent@cluster`). When unset, turns run against the local cluster.
    pub remote_agent: Option<(String, String)>, // (agent_name, cluster)
    /// Runtime-only role controlling how bare agent names route to NATS.
    /// Cluster mode disables the reserved local route without changing named routes.
    pub nats_routing: NatsRouting,
    pub tui_before_editor: Option<Box<dyn FnMut() + Send + Sync>>,
    pub tui_after_editor: Option<Box<dyn FnMut() + Send + Sync>>,
    /// Runtime-only override for tool-use confirmation prompts. When set (via
    /// worker-side NATS message), tool-use confirmation requests are
    /// resolved through this callback instead of the default `inquire`
    /// terminal prompt, so confirmation renders as a native ratatui modal
    /// rather than fighting the alternate-screen TUI. `None` keeps the
    /// CLI/inquire behavior.
    pub tui_confirm_tool_use: Option<Arc<crate::tool::ConfirmToolUseFn>>,

    /// Override the directory used for editor temp files — used in tests so
    /// the after-hook closure can find the file without scanning the global
    /// temp directory. Never set in production.
    pub temp_dir_override: Option<std::path::PathBuf>,
}

impl std::ops::Deref for Config {
    type Target = ConfigData;
    fn deref(&self) -> &ConfigData {
        &self.data
    }
}

impl std::ops::DerefMut for Config {
    fn deref_mut(&mut self) -> &mut ConfigData {
        &mut self.data
    }
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("data", &self.data)
            .field("clients", &self.clients)
            .field("tool_servers", &self.tool_servers)
            .field("macro_flag", &self.macro_flag)
            .field("info_flag", &self.info_flag)
            .field("agent_variables", &self.agent_variables)
            .field("model", &self.model)
            .field("tools", &self.tools)
            .field("working_mode", &self.working_mode)
            .field("last_message", &self.last_message)
            .field("session", &self.session)
            .field("rag", &self.rag)
            .field("agent", &self.agent)
            .finish_non_exhaustive()
    }
}

impl Clone for Config {
    fn clone(&self) -> Self {
        Self {
            data: self.data.clone(),
            run_context: self.run_context.clone(),
            timing_run: self.timing_run.clone(),
            clients: self.clients.clone(),
            nats_servers: self.nats_servers.clone(),
            tool_servers: self.tool_servers.clone(),
            script_tool_catalog: self.script_tool_catalog.clone(),
            model_cooldowns: self.model_cooldowns.clone(),
            macro_flag: self.macro_flag,
            info_flag: self.info_flag,
            show_sequence_numbers: self.show_sequence_numbers,
            show_timestamps: self.show_timestamps,
            agent_variables: self.agent_variables.clone(),
            model: self.model.clone(),
            tools: self.tools.clone(),
            nats_tool_declarations: Arc::clone(&self.nats_tool_declarations),
            nats_served_tool_names: Arc::clone(&self.nats_served_tool_names),
            working_mode: self.working_mode.clone(),
            last_message: self.last_message.clone(),
            session: self.session.clone(),
            maintenance_abort: self.maintenance_abort.clone(),
            rag: self.rag.clone(),
            agent: self.agent.clone(),
            remote_agent: self.remote_agent.clone(),
            nats_routing: self.nats_routing.clone(),
            tui_before_editor: None,
            tui_after_editor: None,
            tui_confirm_tool_use: self.tui_confirm_tool_use.clone(),
            temp_dir_override: self.temp_dir_override.clone(),
        }
    }
}

impl Config {
    /// Build an isolated copy of this config for running a single prompt in
    /// its own session, without disturbing the original.
    ///
    /// SHARED (cheap `Arc`/value clones — the fork sees the same underlying
    /// runtime resources): `rag`,
    /// `model_cooldowns`, plus config data, clients, model, tools, agent, and
    /// all flags/overrides.
    ///
    /// ISOLATED / RESET: `session` is `None` so the caller can attach its own
    /// session (via `use_session`) without racing the source config's active
    /// session. The two `tui_*_editor` hooks are dropped to `None` — they are
    /// non-`Clone` `FnMut` trait objects and server prompt paths never
    /// invokes interactive editor hooks, so dropping them is both safe and
    /// required.
    pub fn fork_session_scope(&self) -> Config {
        Config {
            data: self.data.clone(),
            run_context: self.run_context.clone(),
            timing_run: None,
            clients: self.clients.clone(),
            nats_servers: self.nats_servers.clone(),
            tool_servers: self.tool_servers.clone(),
            script_tool_catalog: self.script_tool_catalog.clone(),
            model_cooldowns: self.model_cooldowns.clone(),
            macro_flag: self.macro_flag,
            info_flag: self.info_flag,
            show_sequence_numbers: self.show_sequence_numbers,
            show_timestamps: self.show_timestamps,
            agent_variables: self.agent_variables.clone(),
            model: self.model.clone(),
            tools: self.tools.clone(),
            nats_tool_declarations: Arc::clone(&self.nats_tool_declarations),
            nats_served_tool_names: Arc::clone(&self.nats_served_tool_names),
            working_mode: self.working_mode.clone(),
            last_message: self.last_message.clone(),
            session: None,
            maintenance_abort: None,
            rag: self.rag.clone(),
            agent: self.agent.clone(),
            remote_agent: self.remote_agent.clone(),
            nats_routing: self.nats_routing.clone(),
            // Server prompt paths never invoke editor hooks. Drop them so
            // forked prompt configs can own isolated session state without
            // trying to clone `FnMut` trait objects.
            tui_before_editor: None,
            tui_after_editor: None,
            tui_confirm_tool_use: self.tui_confirm_tool_use.clone(),
            temp_dir_override: self.temp_dir_override.clone(),
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            data: ConfigData::default(),
            run_context: None,
            timing_run: None,

            clients: vec![],
            nats_servers: vec![],
            tool_servers: vec![],
            script_tool_catalog: Default::default(),

            model_cooldowns: std::sync::Arc::new(parking_lot::Mutex::new(Default::default())),
            macro_flag: false,
            info_flag: false,
            show_sequence_numbers: ConfigData::default().show_sequence_numbers,
            show_timestamps: ConfigData::default().show_timestamps,
            agent_variables: None,

            model: Default::default(),
            tools: Default::default(),
            nats_tool_declarations: Arc::new(parking_lot::RwLock::new(Vec::new())),
            nats_served_tool_names: Arc::new(parking_lot::RwLock::new(Default::default())),
            working_mode: WorkingMode::Cmd,
            last_message: None,

            session: None,
            maintenance_abort: None,
            rag: None,
            agent: None,
            remote_agent: None,
            nats_routing: NatsRouting::default(),
            tui_before_editor: None,
            tui_after_editor: None,
            tui_confirm_tool_use: None,
            temp_dir_override: None,
        }
    }
}

/// The lock around a [`Config`]. Contended waits leave the Tokio worker
/// free; see [`lock`] for why that matters.
pub type ConfigLock = lock::YieldingRwLock<Config>;

pub type GlobalConfig = Arc<ConfigLock>;

impl Config {
    pub fn state(&self) -> StateFlags {
        let mut flags = StateFlags::empty();
        if let Some(session) = &self.session {
            if session.is_empty() {
                flags |= StateFlags::SESSION_EMPTY;
            } else {
                flags |= StateFlags::SESSION;
            }
            if session.agent_name().is_some() {
                flags |= StateFlags::AGENT;
            }
        }
        if self.agent.is_some() {
            flags |= StateFlags::AGENT;
        }
        if self.rag.is_some() {
            flags |= StateFlags::RAG;
        }
        flags
    }

    pub fn serve_addr(&self) -> String {
        self.serve_addr.clone().unwrap_or_else(|| SERVE_ADDR.into())
    }

    pub fn edit_config(&mut self) -> Result<()> {
        let config_path = Self::config_file();
        self.edit_with_tui_hooks(|this| {
            let editor = this.editor()?;
            edit_file(&editor, &config_path)
        })?;
        crate::utils::emit_info(format!(
            "NOTE: Remember to restart harnx if there are changes made.\nConfig files:\n  {}\n  {}/\n  {}/",
            config_path.display(),
            Self::clients_dir().display(),
            Self::tool_servers_dir().display(),
        ));
        Ok(())
    }

    pub fn current_model(&self) -> &Model {
        if let Some(session) = self.session.as_ref() {
            session.model()
        } else if let Some(agent) = self.agent.as_ref() {
            agent.model()
        } else {
            &self.model
        }
    }

    pub fn current_model_id(&self) -> Option<String> {
        let id = self.current_model().id();
        if id.is_empty() {
            None
        } else {
            Some(id)
        }
    }

    pub fn extract_agent(&self) -> Agent {
        // When an explicit agent is active, prefer it over the session-derived
        // agent. The in-memory agent has the full configuration from the agent
        // file (including retry settings, hooks, etc.) that may not be stored
        // in the session log. The session-derived agent is used when no
        // explicit agent is active.
        if let Some(agent) = self.agent.as_ref() {
            agent.clone()
        } else if let Some(session) = self.session.as_ref() {
            self::session::to_agent(session)
        } else {
            let mut agent = Agent::new(AgentConfig::from_prompt(""));
            agent.set_model(self.model.clone());
            agent.set_temperature(self.temperature);
            agent.set_top_p(self.top_p);
            agent.set_use_tools(self.use_tools.clone());
            agent
        }
    }

    /// Package of the currently active agent (e.g. `Some("pantheon")` for
    /// `pantheon/daedalus`, `None` for a top-level agent). Used to spell
    /// package-aware handoff tool declarations consistently across the engine
    /// allow-list, the tool list sent to the LLM, CLI listings, and shell
    /// completion (#709).
    pub fn active_package(&self) -> Option<String> {
        harnx_core::package_namespace::pkg_from_qualified(self.extract_agent().name())
            .map(str::to_string)
    }

    pub fn resolved_hooks(&self) -> HooksConfig {
        let global = self.hooks.clone().unwrap_or_default();
        if let Some(agent) = &self.agent {
            if let Some(agent_hooks) = agent.hooks() {
                return HooksConfig::merge(&global, agent_hooks);
            }
        }
        *global
    }

    pub fn info(&self) -> Result<String> {
        if let Some(agent) = &self.agent {
            let output = agent.export()?;
            if let Some(session) = &self.session {
                let session = session
                    .export()?
                    .split('\n')
                    .map(|v| format!("  {v}"))
                    .collect::<Vec<_>>()
                    .join("\n");
                Ok(format!("{output}session:\n{session}"))
            } else {
                Ok(output)
            }
        } else if let Some(session) = &self.session {
            session.export()
        } else if let Some(rag) = &self.rag {
            rag.export()
        } else {
            self.sysinfo()
        }
    }

    // qual:allow(complexity, max_function_lines=69) reason: "sysinfo is a single flat YAML dump of the effective config; splitting it per section would hurt greppability for operators."
    pub fn sysinfo(&self) -> Result<String> {
        let display_path = |path: &Path| path.display().to_string();
        let wrap = self
            .wrap
            .clone()
            .map_or_else(|| String::from("no"), |v| v.to_string());
        let (rag_reranker_model, rag_top_k) = match &self.rag {
            Some(rag) => rag.get_config(),
            None => (self.rag_reranker_model.clone(), self.rag_top_k),
        };
        let agent = self.extract_agent();
        let mut items = vec![
            ("model", agent.model().id()),
            ("temperature", format_option_value(&agent.temperature())),
            ("top_p", format_option_value(&agent.top_p())),
            (
                "use_tools",
                agent
                    .use_tools()
                    .map(|v| v.join(","))
                    .unwrap_or_else(|| "null".into()),
            ),
            (
                "max_output_tokens",
                agent
                    .model()
                    .max_tokens_param()
                    .map(|v| format!("{v} (current model)"))
                    .unwrap_or_else(|| "null".into()),
            ),
            ("compress_threshold", self.compress_threshold.to_string()),
            (
                "rag_reranker_model",
                format_option_value(&rag_reranker_model),
            ),
            ("rag_top_k", rag_top_k.to_string()),
            ("dry_run", self.dry_run.to_string()),
            ("tool_use", self.tool_use.to_string()),
            ("stream", self.stream.to_string()),
            ("save", self.save.to_string()),
            ("keybindings", self.keybindings.clone()),
            ("wrap", wrap),
            ("wrap_code", self.wrap_code.to_string()),
            ("highlight", self.highlight.to_string()),
            ("theme", format_option_value(&self.theme)),
            ("config_file", display_path(&Self::config_file())),
            ("env_file", display_path(&Self::env_file())),
            ("rags_dir", display_path(&Self::rags_dir())),
            ("macros_dir", display_path(&Self::macros_dir())),
            ("messages_file", display_path(&self.messages_file())),
        ];
        if let Some(hooks) = &self.hooks {
            let count = harnx_core::hooks::HookEventKind::ALL
                .iter()
                .map(|event| hooks.list(*event).entries.len())
                .sum::<usize>();
            items.push(("hooks", count.to_string()));
        }
        if let Some(settings) = harnx_core::logging::current() {
            items.push(("log_level", settings.level.to_string()));
            items.push(("log_output", settings.dest_display()));
        }
        let output = items
            .iter()
            .map(|(name, value)| format!("{name:<24}{value}\n"))
            .collect::<Vec<String>>()
            .join("");
        Ok(output)
    }

    pub fn delete(_config: &GlobalConfig, kind: &str) -> Result<()> {
        let (dir, file_ext) = match kind {
            "agent" => (Self::agents_config_dir(), Some(".md")),
            "rag" => (Self::rags_dir(), Some(".yaml")),
            "macro" => (Self::macros_dir(), Some(".yaml")),
            "agent-data" => (Self::agents_data_dir(), None),
            _ => bail!("Unknown kind '{kind}'"),
        };

        let names = Self::deletable_names(&dir, file_ext);
        if names.is_empty() {
            bail!("No {kind} to delete")
        }

        let select_names = Self::prompt_delete_selection(kind, names)?;
        for name in select_names {
            Self::delete_entry(&dir, file_ext, kind, &name)?;
        }
        crate::utils::emit_info(format!("✓ Successfully deleted {kind}."));
        Ok(())
    }

    /// List the deletable item names in `dir`. With `Some(ext)`, returns file
    /// stems whose extension matches; with `None`, returns subdirectory names.
    fn deletable_names(dir: &Path, file_ext: Option<&str>) -> Vec<String> {
        let Ok(entries) = read_dir(dir) else {
            return vec![];
        };
        let mut names = vec![];
        for entry in entries.flatten() {
            let name = entry.file_name();
            match file_ext {
                Some(file_ext) => {
                    if let Some(stem) = name.to_string_lossy().strip_suffix(file_ext) {
                        names.push(stem.to_string());
                    }
                }
                None => {
                    if entry.path().is_dir() {
                        names.push(name.to_string_lossy().to_string());
                    }
                }
            }
        }
        names.sort_unstable();
        names
    }

    /// Prompt the user to multi-select which `kind` items to delete, requiring
    /// at least one selection.
    fn prompt_delete_selection(kind: &str, names: Vec<String>) -> Result<Vec<String>> {
        MultiSelect::new(&format!("Select {kind} to delete:"), names)
            .with_validator(|list: &[ListOption<&String>]| {
                if list.is_empty() {
                    Ok(Validation::Invalid(
                        "At least one item must be selected".into(),
                    ))
                } else {
                    Ok(Validation::Valid)
                }
            })
            .prompt()
            .map_err(Into::into)
    }

    /// Remove a single named entry — a file (`Some(ext)`) or a directory (`None`).
    fn delete_entry(dir: &Path, file_ext: Option<&str>, kind: &str, name: &str) -> Result<()> {
        let fail = |path: &Path| format!("Failed to delete {kind} at '{}'", path.display());
        match file_ext {
            Some(ext) => {
                let path = dir.join(format!("{name}{ext}"));
                remove_file(&path).with_context(|| fail(&path))
            }
            None => {
                let path = dir.join(name);
                remove_dir_all(&path).with_context(|| fail(&path))
            }
        }
    }

    pub(super) fn edit_with_tui_hooks<T, F>(&mut self, f: F) -> Result<T>
    where
        F: FnOnce(&mut Self) -> Result<T>,
    {
        if let Some(before) = self.tui_before_editor.as_mut() {
            before();
        }
        let result = f(self);
        if let Some(after) = self.tui_after_editor.as_mut() {
            after();
        }
        result
    }

    pub fn active_tool_names(&self) -> HashSet<String> {
        let agent = self.extract_agent();
        let use_tools = match agent.use_tools() {
            Some(v) => v,
            None => return HashSet::new(),
        };
        let use_tools_str = use_tools.join(",");
        // Generate handoff declarations relative to the active agent's package
        // so their names match the package-aware spelling exposed to the agent
        // and decoded by the engine (#709).
        let active_pkg =
            harnx_core::package_namespace::pkg_from_qualified(agent.name()).map(str::to_string);
        let (declarations, _) =
            self.tool_declarations_for_use_tools(Some(&use_tools_str), active_pkg.as_deref());
        let declaration_names: HashSet<String> =
            declarations.iter().map(|d| d.name.clone()).collect();
        let mut names = HashSet::new();
        for item in use_tools.iter().map(|s| s.trim()) {
            if let Some(values) = self.toolsets.get(item) {
                names.extend(
                    values
                        .iter()
                        .filter(|v| declaration_names.contains(v.as_str()))
                        .cloned(),
                );
            } else {
                let selector = tool_name_selector(item);
                names.extend(
                    declaration_names
                        .iter()
                        .filter(|n| selector.is_match(n))
                        .cloned(),
                );
            }
        }
        names
    }

    pub fn exit_agent_session(&mut self) -> Result<()> {
        self.exit_session()?;
        if let Some(agent) = self.agent.as_mut() {
            agent.exit_session();
            if self.working_mode.is_tui() {
                self.init_agent_shared_variables()?;
            }
        }
        Ok(())
    }

    pub fn editor(&self) -> Result<String> {
        EDITOR.get_or_init(move || {
            let editor = self.editor.clone()
                .or_else(|| env::var("VISUAL").ok().or_else(|| env::var("EDITOR").ok()))
                .unwrap_or_else(|| {
                    if cfg!(windows) {
                        "notepad".to_string()
                    } else {
                        "nano".to_string()
                    }
                });
            which::which(&editor).ok().map(|_| editor)
        })
        .clone()
        .ok_or_else(|| anyhow!("Editor not found. Please add the `editor` configuration or set the $EDITOR or $VISUAL environment variable."))
    }

    pub fn sync_models_url(&self) -> String {
        self.sync_models_url
            .clone()
            .unwrap_or_else(|| SYNC_MODELS_URL.into())
    }

    pub async fn sync_models(url: &str, abort_signal: AbortSignal) -> Result<()> {
        let content = abortable_run_with_spinner(fetch(url), "Fetching models.yaml", abort_signal)
            .await
            .with_context(|| format!("Failed to fetch '{url}'"))?;
        crate::utils::emit_info(format!("✓ Fetched '{url}'"));
        let list = serde_yaml::from_str::<Vec<ProviderModels>>(&content)
            .with_context(|| "Failed to parse models.yaml")?;
        let models_override = ModelsOverride {
            version: env!("CARGO_PKG_VERSION").to_string(),
            list,
        };
        let models_override_data =
            serde_yaml::to_string(&models_override).with_context(|| "Failed to serde {}")?;

        let model_override_path = Self::models_override_file();
        ensure_parent_exists(&model_override_path)?;
        std::fs::write(&model_override_path, models_override_data)
            .with_context(|| format!("Failed to write to '{}'", model_override_path.display()))?;
        crate::utils::emit_info(format!("✓ Updated '{}'", model_override_path.display()));
        Ok(())
    }

    pub fn loal_models_override() -> Result<Vec<ProviderModels>> {
        let model_override_path = Self::models_override_file();
        let err = || {
            format!(
                "Failed to load models at '{}'",
                model_override_path.display()
            )
        };
        let content = read_to_string(&model_override_path).with_context(err)?;
        let models_override: ModelsOverride = serde_yaml::from_str(&content).with_context(err)?;
        if models_override.version != env!("CARGO_PKG_VERSION") {
            bail!("Incompatible version")
        }
        Ok(models_override.list)
    }

    pub fn light_theme(&self) -> bool {
        matches!(self.theme.as_deref(), Some("light"))
    }

    pub fn render_options(&self) -> Result<RenderOptions> {
        let theme = if self.highlight {
            let theme_mode = if self.light_theme() { "light" } else { "dark" };
            let theme_filename = format!("{theme_mode}.tmTheme");
            let theme_path = Self::local_path(&theme_filename);
            if theme_path.exists() {
                let theme = ThemeSet::get_theme(&theme_path)
                    .with_context(|| format!("Invalid theme at '{}'", theme_path.display()))?;
                Some(theme)
            } else {
                Some(harnx_render::load_builtin_theme(self.light_theme())?)
            }
        } else {
            None
        };
        let wrap = if *IS_STDOUT_TERMINAL {
            self.wrap.clone()
        } else {
            None
        };
        let truecolor = matches!(
            env::var("COLORTERM").as_ref().map(|v| v.as_str()),
            Ok("truecolor")
        );
        Ok(RenderOptions::new(theme, wrap, self.wrap_code, truecolor))
    }

    /// Render a status line showing agent name and session ID.
    ///
    /// When `use_icons` is true, an appropriate icon leads the line:
    /// - `🤖 <agent> ▸ <session>` when an agent is active
    /// - `💬 <session>` when only a session is active (no robot icon)
    ///
    /// When `use_icons` is false, icons are omitted (used for spinner where
    /// the braille animation frame serves as the leading character).
    pub fn render_status_line(&self, use_icons: bool) -> String {
        let agent_name = if let Some(agent) = &self.agent {
            Some(agent.name().to_string())
        } else {
            let agent = self.extract_agent();
            if agent.name() != TEMP_AGENT_NAME {
                Some(agent.name().to_string())
            } else {
                None
            }
        };
        let session_name = self.session.as_ref().map(|s| s.id().to_string());
        let model_id = self.current_model_id();

        match (agent_name, model_id, session_name, use_icons) {
            (Some(agent), Some(model), Some(session), true) => {
                format!("🤖 {} ▸ {} ▸ {}", agent, model, session)
            }
            (Some(agent), Some(model), Some(session), false) => {
                format!("{} ▸ {} ▸ {}", agent, model, session)
            }
            (Some(agent), Some(model), None, true) => format!("🤖 {} ▸ {}", agent, model),
            (Some(agent), Some(model), None, false) => format!("{} ▸ {}", agent, model),
            (Some(agent), None, Some(session), true) => format!("🤖 {} ▸ {}", agent, session),
            (Some(agent), None, Some(session), false) => format!("{} ▸ {}", agent, session),
            (Some(agent), None, None, true) => format!("🤖 {}", agent),
            (Some(agent), None, None, false) => agent,
            (None, _, Some(session), true) => format!("💬 {}", session),
            (None, _, Some(session), false) => session,
            (None, _, None, _) => String::new(),
        }
    }

    pub fn print_markdown(&self, text: &str) -> Result<()> {
        let rendered = if *IS_STDOUT_TERMINAL {
            let render_options = self.render_options()?;
            let mut markdown_render = MarkdownRender::init(render_options)?;
            markdown_render.render(text)
        } else {
            text.to_string()
        };
        crate::utils::emit_info(rendered);
        Ok(())
    }

    pub fn before_chat_completion(&mut self, input: &mut Input) -> Result<()> {
        self.prepare_session_input(input)?;
        self.record_model_input(input);
        Ok(())
    }

    pub(crate) fn prepare_session_input(&mut self, input: &mut Input) -> Result<()> {
        if !self.dry_run && input.with_session() {
            if let Some(session) = self.session.as_mut() {
                session::prepare_input(session, input)?;
            }
        }
        Ok(())
    }

    pub(crate) fn record_model_input(&mut self, input: &Input) {
        self.last_message = Some(LastMessage::new(input.clone(), String::new()));
    }

    /// Record token usage without saving any new message — the
    /// round's transcript entries are being written separately by the
    /// split [`append_session_tool_calls`] / [`append_session_tool_results`]
    /// pair. Callers use this to keep `completion_usage` current on
    /// the session while driving the two-phase save directly.
    ///
    /// This feeds session cumulative totals (`Session.completion_usage`) used by
    /// the status bar. It is **unrelated** to `ModelEvent::Final.usage`, which is a
    /// display-only per-turn sum.
    pub fn record_completion_usage(&mut self, usage: &crate::client::CompletionTokenUsage) {
        if let Some(session) = &mut self.session {
            session.add_completion_usage(usage);
        }
    }

    fn discontinuous_last_message(&mut self) {
        if let Some(last_message) = self.last_message.as_mut() {
            last_message.continuous = false;
        }
    }

    pub(crate) fn init_agent_shared_variables(&mut self) -> Result<()> {
        let agent = match self.agent.as_mut() {
            Some(v) => v,
            None => return Ok(()),
        };
        if !agent.defined_variables().is_empty() && agent.shared_variables().is_empty() {
            let mut config_variables = AgentVariables::default();
            if let Some(v) = &self.agent_variables {
                config_variables.extend(v.clone());
            }
            let new_variables = self::agent::init_agent_variables(
                agent.defined_variables(),
                &config_variables,
                self.info_flag,
            )?;
            agent.set_shared_variables(new_variables);
        }
        Ok(())
    }

    fn init_agent_session_variables(&mut self, new_session: bool) -> Result<()> {
        let (agent, session) = match (self.agent.as_mut(), self.session.as_mut()) {
            (Some(agent), Some(session)) => (agent, session),
            _ => return Ok(()),
        };
        if new_session {
            let shared_variables = agent.shared_variables().clone();
            let session_variables =
                if !agent.defined_variables().is_empty() && shared_variables.is_empty() {
                    let mut config_variables = AgentVariables::default();
                    if let Some(v) = &self.agent_variables {
                        config_variables.extend(v.clone());
                    }
                    let new_variables = self::agent::init_agent_variables(
                        agent.defined_variables(),
                        &config_variables,
                        self.info_flag,
                    )?;
                    agent.set_shared_variables(new_variables.clone());
                    new_variables
                } else {
                    shared_variables
                };
            agent.set_session_variables(session_variables);
            session.sync_agent(agent)?;
        } else if agent.defined_variables().is_empty() {
            let variables = session.agent_variables();
            agent.set_session_variables(variables.clone());
        } else {
            // Restoring an existing session: re-resolve defined variables against
            // the persisted map so newly-added variables pick up their defaults.
            // `resolve_agent_variable` returns an existing value before falling
            // back to a default, so previously-saved values are preserved.
            let mut base_variables = session.agent_variables().clone();
            if let Some(config_variables) = &self.agent_variables {
                base_variables.extend(config_variables.clone());
            }
            let resolved_variables = self::agent::init_agent_variables(
                agent.defined_variables(),
                &base_variables,
                self.info_flag,
            )?;
            agent.set_shared_variables(resolved_variables.clone());
            agent.set_session_variables(resolved_variables);
            session.sync_agent(agent)?;
        }
        Ok(())
    }

    /// Expand configured toolset names before discovery or server activation.
    /// Keep selectors (including globs) intact until a live inventory is available.
    pub fn expanded_tool_selectors(&self, use_tools: &str) -> Vec<String> {
        split_tool_selectors(use_tools)
            .into_iter()
            .flat_map(|selector| {
                let selector = selector.trim();
                self.toolsets
                    .get(selector)
                    .cloned()
                    .unwrap_or_else(|| vec![selector.to_string()])
            })
            .collect()
    }

    /// Expand an agent's `use_tools` selectors for offline display
    /// (`harnx info agent`, the TUI agent-info overlay).
    ///
    /// Tool-server tools (bash_*, fs_*, …) are declared by workers at runtime,
    /// so this process may not know their declarations — only builtins and
    /// synthetic handoff tools are available offline (#2628). Never drop a
    /// selector just because no local declaration matches: keep every selector
    /// verbatim in its configured order, expand toolsets, deduplicate, and for
    /// glob selectors (including `*`) also append the declarations this process
    /// knows, so a wildcard cannot silently shrink to "just builtins".
    pub fn expand_use_tools(
        &self,
        use_tools: Option<&[String]>,
        active_pkg: Option<&str>,
    ) -> Vec<String> {
        // Handle None or empty selectors → empty list (no tools)
        let use_tools = match use_tools {
            Some(selectors) if !selectors.is_empty() => selectors,
            _ => return Vec::new(),
        };

        let selectors_str = use_tools.join(",");
        // Toolset names expand to their contents; every other selector stays
        // verbatim, known or not.
        let expanded_selectors = self.expanded_tool_selectors(&selectors_str);

        let (declarations, _) =
            self.tool_declarations_for_use_tools(Some(&selectors_str), active_pkg);

        let mut seen = HashSet::new();
        let mut expanded = Vec::new();
        for selector in &expanded_selectors {
            let selector = selector.trim();
            if selector.is_empty() || !seen.insert(selector) {
                continue;
            }
            expanded.push(selector.to_string());
            // Glob selectors also list the declarations known in this process;
            // the worker may resolve them against tool-server tools that are
            // not discoverable here.
            if is_glob(selector) {
                let compiled = tool_name_selector(selector);
                for declaration in &declarations {
                    if compiled.is_match(&declaration.name)
                        && seen.insert(declaration.name.as_str())
                    {
                        expanded.push(declaration.name.clone());
                    }
                }
            }
        }
        expanded
    }

    pub fn tool_declarations_for_use_tools(
        &self,
        use_tools: Option<&str>,
        active_pkg: Option<&str>,
    ) -> (Vec<ToolDeclaration>, HashMap<String, String>) {
        let script_tools = self.accepted_script_tools();
        let nats_declarations = self.nats_tool_declarations_snapshot();
        self.tool_declarations_for_use_tools_with_script_tools(
            use_tools,
            active_pkg,
            &nats_declarations,
            &script_tools,
        )
    }

    /// The config's current NATS tool declarations, captured once. A tool
    /// round threads this set through every derivation (accepted view,
    /// declarations, bash inner catalog) so a discovery refresh between two
    /// reads cannot desynchronize them.
    pub(crate) fn nats_tool_declarations_snapshot(&self) -> Vec<ToolDeclaration> {
        self.nats_tool_declarations.read().clone()
    }

    /// Same selection with a precomputed accepted script-tool view (decision
    /// 12): a tool round snapshots the view once and serves both declarations
    /// and the script provider from that snapshot, so a discovery refresh
    /// between the two cannot make the round advertise a script tool it will
    /// not serve. An empty `script_tools` is not just an optimization: it is
    /// how contexts without a script evaluation slot (lifecycle hooks, operator
    /// `.call`, non-Bash reservation calls, orphan repair) and inner-selector
    /// resolution exclude script tools. Operator and reserved Bash contexts
    /// install a slot. `nats_declarations` must come from the same round
    /// capture as `script_tools`.
    pub(crate) fn tool_declarations_for_use_tools_with_script_tools(
        &self,
        use_tools: Option<&str>,
        active_pkg: Option<&str>,
        nats_declarations: &[ToolDeclaration],
        script_tools: &[Arc<script_tools::ResolvedScriptTool>],
    ) -> (Vec<ToolDeclaration>, HashMap<String, String>) {
        let mut declarations = self.tools.declarations();
        declarations.extend(nats_declarations.iter().cloned());
        // Script tools join the same selectable catalog (R3): literal names,
        // globs and toolsets resolve them exactly like base tools, and the
        // caller's snapshot already removed base-name collisions.
        declarations.extend(
            script_tools
                .iter()
                .map(|tool| script_tools::script_tool_declaration(tool.definition())),
        );
        let mut handoff_targets = HashMap::new();
        if let Some(use_tools) = use_tools {
            let selectors = self.expanded_tool_selectors(use_tools);
            let (filtered_handoff_declarations, filtered_handoff_targets) =
                self.filtered_handoff_declarations(&selectors, active_pkg);
            declarations.extend(filtered_handoff_declarations);
            handoff_targets.extend(filtered_handoff_targets);
            declarations.extend(builtin_tool_declarations(&selectors));
        }

        let mut seen = HashSet::new();
        declarations.retain(|declaration| seen.insert(declaration.name.clone()));
        (declarations, handoff_targets)
    }
    fn filtered_handoff_declarations(
        &self,
        selectors: &[String],
        active_pkg: Option<&str>,
    ) -> (Vec<ToolDeclaration>, HashMap<String, String>) {
        // Only generate handoff tool declarations when the agent's use_tools
        // actually requests a *_session_handoff tool. Generating them
        // unconditionally would inject extra tool declarations into agents
        // that don't need them, changing LLM request payloads (#303).
        //
        // Use the toolset-expanded `selectors` (not the raw `use_tools`)
        // so a handoff selector or `*` reached via a toolset is honored,
        // matching how MCP tools are selected above.
        if !selectors.iter().any(|v| {
            let v = v.trim();
            v.ends_with("_session_handoff") || v == "*" || selector_could_match_server(v, "")
        }) {
            return (Vec::new(), HashMap::new());
        }

        let (handoff_declarations, targets) = handoff_tool_declarations_for_agents(active_pkg);
        let compiled_selectors: Vec<(&str, ToolSelector)> = selectors
            .iter()
            .map(|selector| {
                let selector = selector.trim();
                (selector, tool_name_selector(selector))
            })
            .collect();
        let mut filtered_handoff_declarations = Vec::new();
        let mut handoff_targets = HashMap::new();
        for declaration in handoff_declarations {
            let handoff_display_name = declaration
                .name
                .strip_suffix("_session_handoff")
                .unwrap_or(&declaration.name);
            if compiled_selectors.iter().any(|(selector, compiled)| {
                selector_could_match_server(selector, handoff_display_name)
                    || compiled.is_match(&declaration.name)
            }) {
                if let Some(target) = targets.get(handoff_display_name) {
                    handoff_targets.insert(handoff_display_name.to_string(), target.clone());
                }
                filtered_handoff_declarations.push(declaration);
            }
        }
        (filtered_handoff_declarations, handoff_targets)
    }
}

bitflags::bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub struct StateFlags: u32 {
        const SESSION_EMPTY = 1 << 0;
        const SESSION = 1 << 1;
        const RAG = 1 << 2;
        const AGENT = 1 << 3;
    }
}

pub(crate) async fn ensure_parent_exists_async(path: &Path) -> Result<()> {
    if tokio::fs::metadata(path).await.is_ok() {
        return Ok(());
    }
    let parent = path
        .parent()
        .ok_or_else(|| anyhow!("Failed to write to '{}', No parent path", path.display()))?;
    if tokio::fs::metadata(parent).await.is_err() {
        tokio::fs::create_dir_all(parent).await.with_context(|| {
            format!(
                "Failed to write to '{}', Cannot create parent directory",
                path.display()
            )
        })?;
    }
    Ok(())
}

fn read_env_value<T>(key: &str) -> Option<Option<T>>
where
    T: std::str::FromStr,
{
    let value = env::var(key).ok()?;
    let value = parse_value(&value).ok()?;
    Some(value)
}

fn parse_value<T>(value: &str) -> Result<Option<T>>
where
    T: std::str::FromStr,
{
    let value = if value == "null" {
        None
    } else {
        let value = match value.parse() {
            Ok(value) => value,
            Err(_) => bail!("Invalid value '{}'", value),
        };
        Some(value)
    };
    Ok(value)
}

fn read_env_bool(key: &str) -> Option<Option<bool>> {
    let value = env::var(key).ok()?;
    Some(parse_bool(&value))
}

fn map_completion_values<T: ToString>(value: Vec<T>) -> Vec<(String, Option<String>)> {
    value.into_iter().map(|v| (v.to_string(), None)).collect()
}

pub(super) fn update_rag<F>(config: &GlobalConfig, f: F) -> Result<()>
where
    F: FnOnce(&mut Rag) -> Result<()>,
{
    let mut rag = match config.read().rag.clone() {
        Some(v) => v.as_ref().clone(),
        None => bail!("No RAG"),
    };
    f(&mut rag)?;
    config.write().rag = Some(Arc::new(rag));
    Ok(())
}

fn format_option_value<T>(value: &Option<T>) -> String
where
    T: std::fmt::Display,
{
    match value {
        Some(value) => value.to_string(),
        None => "null".to_string(),
    }
}

#[cfg(test)]
mod compaction_tests;
#[cfg(test)]
mod remote_agent_tests;
#[cfg(test)]
mod session_id_tests;
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_extra;
#[cfg(test)]
mod tool_selection_tests;
