//! Deterministic, script-driven mock MCP server.
//!
//! Advertises a fixed set of tools (defined in a YAML script) and returns
//! canned results for each `tools/call` in order. Used to fake a realistic
//! agent coding session in demo recordings without running any real tools.
//!
//! # Script format
//!
//! ```yaml
//! tools:
//!   - name: read_file
//!     description: Read a file from the project.
//!     call_template: "read {{ args.path }}"
//!   - name: run
//!     description: Run a shell command.
//!     call_template: "```sh\n$ {{ args.command }}\n```"
//! responses:
//!   - "pub fn add(a: i64, b: i64) -> i64 { a + b }"
//!   - "running 1 test\ntest result: ok. 1 passed"
//! fallback: "(no more scripted responses)"
//! ```
//!
//! A tool may also set `input_schema` to advertise its own argument schema
//! (`properties`, `required`, ...) instead of the permissive default.
//!
//! Tool calls consume `responses` in order (FIFO). Once exhausted, `fallback`
//! is returned. `call_template`, when present, is emitted in the tool's `_meta`
//! so the harnx TUI renders the call nicely (the same mechanism the real bash
//! MCP server uses).

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ErrorData,
    Implementation, ListToolsResult, MetaObject, PaginatedRequestParams, ServerCapabilities,
    ServerConfig, Tool,
};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::ServerHandler;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::sync::atomic::{AtomicUsize, Ordering};

/// One tool advertised by the mock server.
#[derive(Debug, Clone, Deserialize)]
pub struct MockToolDef {
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// MiniJinja template the TUI uses to render the tool call (via `_meta`).
    #[serde(default)]
    pub call_template: Option<String>,
    /// Advertised JSON Schema for the tool's arguments. Defaults to a
    /// permissive object schema with no declared properties.
    #[serde(default)]
    pub input_schema: Option<Map<String, Value>>,
}

/// Parsed mock-MCP script.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct MockMcpScript {
    #[serde(default)]
    pub tools: Vec<MockToolDef>,
    /// Canned tool results, consumed in order across all `tools/call` requests.
    #[serde(default)]
    pub responses: Vec<String>,
    /// Returned once `responses` is exhausted.
    #[serde(default)]
    pub fallback: Option<String>,
    /// Artificial delay before each tool result, to pace a recording so it
    /// reads like real work (reading, editing, running tests) rather than an
    /// instant blip. Defaults to 0 (no delay).
    #[serde(default)]
    pub response_delay_ms: u64,
    /// Complete typed MCP result, or a protocol error, instead of canned text.
    #[serde(default)]
    pub call_result: Option<CallToolResult>,
    #[serde(default)]
    pub call_error: Option<ErrorData>,
    #[serde(default)]
    pub initialize_error: Option<ErrorData>,
    #[serde(default)]
    pub disconnect_on_call: bool,
    /// Pin the server to the pre-2026-07-28 protocol revisions, so a client
    /// using the discover-first lifecycle falls back to the legacy
    /// `initialize` handshake. Tests that assert the legacy sequence set
    /// this; the default keeps the modern (MRTR-capable) behavior.
    #[serde(default)]
    pub legacy: bool,
    /// MRTR `input_required` challenges, consumed one per `tools/call` in
    /// order, before the canned results. Fakes a third-party MCP server
    /// that suspends its call asking the user for input (SEP-2322).
    #[serde(default)]
    pub input_required: Vec<MockInputRequired>,
}

/// One scripted MRTR challenge: a confirm-style elicitation with optional
/// opaque request state, like a third-party server would send.
#[derive(Debug, Clone, Deserialize)]
pub struct MockInputRequired {
    pub key: String,
    pub message: String,
    /// JSON value carried as the MRTR `requestState` string.
    #[serde(default)]
    pub request_state: Option<Value>,
}

pub struct MockMcpServer {
    script: MockMcpScript,
    cursor: AtomicUsize,
    /// Cursor for scripted MRTR challenges, separate from `cursor` so
    /// challenges do not consume canned responses.
    challenge_cursor: AtomicUsize,
    request_log: Option<std::path::PathBuf>,
    audit_lock: std::sync::Mutex<()>,
    initialized: tokio::sync::watch::Sender<bool>,
}

impl MockMcpServer {
    /// Build a server from a YAML script string.
    pub fn from_script_str(yaml: &str) -> anyhow::Result<Self> {
        let script: MockMcpScript = serde_yaml::from_str(yaml)?;
        Ok(Self::from_script(script))
    }

    pub fn from_script(script: MockMcpScript) -> Self {
        Self {
            script,
            cursor: AtomicUsize::new(0),
            challenge_cursor: AtomicUsize::new(0),
            request_log: None,
            audit_lock: std::sync::Mutex::new(()),
            initialized: tokio::sync::watch::Sender::new(false),
        }
    }

    pub fn with_request_log(mut self, path: Option<std::path::PathBuf>) -> Self {
        self.request_log = path;
        self
    }

    fn record(&self, method: &str, params: Value) {
        use std::io::Write;
        if let Some(path) = &self.request_log {
            let _guard = self.audit_lock.lock().expect("lock request audit");
            let mut log = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .expect("open request audit");
            writeln!(
                log,
                "{}",
                serde_json::json!({"method":method,"params":params})
            )
            .expect("write request audit");
        }
    }

    pub fn tool_defs(&self) -> &[MockToolDef] {
        &self.script.tools
    }

    pub fn response_delay(&self) -> std::time::Duration {
        std::time::Duration::from_millis(self.script.response_delay_ms)
    }

    /// Resolve the next canned response for a call to `tool_name`.
    ///
    /// Returns `Err` with a message if the tool is not advertised. Otherwise
    /// returns the next unconsumed response, or the fallback text once the
    /// scripted responses are exhausted.
    pub fn next_response(&self, tool_name: &str) -> Result<String, String> {
        if !self.script.tools.iter().any(|t| t.name == tool_name) {
            return Err(format!("unknown tool: {tool_name}"));
        }
        let idx = self.cursor.fetch_add(1, Ordering::SeqCst);
        let response = self.script.responses.get(idx).cloned().unwrap_or_else(|| {
            self.script
                .fallback
                .clone()
                .unwrap_or_else(|| "(no more scripted responses)".to_string())
        });
        Ok(response)
    }

    fn build_tools(&self) -> Vec<Tool> {
        // Permissive schema: the mock LLM supplies whatever arguments the
        // call_template references (path, command, …); accept them all.
        let permissive = Map::from_iter([
            ("type".to_string(), Value::String("object".to_string())),
            ("properties".to_string(), Value::Object(Map::new())),
            ("additionalProperties".to_string(), Value::Bool(true)),
        ]);

        self.tool_defs()
            .iter()
            .map(|def| {
                let mut tool = Tool::new(
                    def.name.clone(),
                    def.description.clone(),
                    def.input_schema
                        .clone()
                        .unwrap_or_else(|| permissive.clone()),
                );
                if let Some(template) = &def.call_template {
                    let meta = json!({ "call_template": template })
                        .as_object()
                        .expect("object literal")
                        .clone();
                    tool = tool.with_meta(MetaObject(meta));
                }
                tool
            })
            .collect()
    }
}

impl ServerHandler for MockMcpServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(
                "harnx-mock-mcp",
                env!("CARGO_PKG_VERSION"),
            ))
            .with_instructions("Deterministic, script-driven mock MCP server for demo recordings.")
    }

    fn supported_protocol_versions(
        &self,
    ) -> std::borrow::Cow<'static, [rmcp::model::ProtocolVersion]> {
        if self.script.legacy {
            std::borrow::Cow::Borrowed(rmcp::model::ProtocolVersion::known_up_to(
                &rmcp::model::ProtocolVersion::V_2025_11_25,
            ))
        } else {
            std::borrow::Cow::Borrowed(rmcp::model::ProtocolVersion::KNOWN_VERSIONS)
        }
    }

    /// A pre-2026 legacy server has no `server/discover` at all: answer with
    /// method-not-found so discover-first clients classify the peer as legacy
    /// and fall back to the `initialize` handshake.
    async fn discover(
        &self,
        _context: RequestContext<RoleServer>,
    ) -> Result<rmcp::model::DiscoverResult, ErrorData> {
        if self.script.legacy {
            return Err(ErrorData::method_not_found::<
                rmcp::model::DiscoverRequestMethod,
            >());
        }
        Ok(rmcp::model::DiscoverResult::from_server_info(
            self.supported_protocol_versions().into_owned(),
            self.get_info(),
        ))
    }

    async fn initialize(
        &self,
        request: rmcp::model::InitializeRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<rmcp::model::InitializeResult, ErrorData> {
        self.record(
            "initialize",
            serde_json::to_value(&request).expect("initialize request JSON"),
        );
        context.peer.set_peer_info(request.clone());
        if let Some(error) = &self.script.initialize_error {
            return Err(error.clone());
        }
        self.negotiate_initialize(&request)
    }

    async fn on_initialized(&self, _context: rmcp::service::NotificationContext<RoleServer>) {
        self.record("notifications/initialized", Value::Null);
        self.initialized.send_replace(true);
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        // rmcp dispatches the notification and request independently. Finish
        // logging the legacy handshake before a list-only client can exit.
        if self.script.legacy && self.request_log.is_some() {
            // The channel stays open while this handler owns the sender.
            let _ = self.initialized.subscribe().wait_for(|done| *done).await;
        }
        self.record("tools/list", Value::Null);
        Ok(ListToolsResult::with_all_items(self.build_tools()))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        self.dispatch_call_tool(request, _context).await
    }
}

impl MockMcpServer {
    /// The tool dispatch: an MRTR `input_required` challenge for the scripted
    /// rounds, then a single-step result.
    async fn dispatch_call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        self.record(
            "tools/call",
            serde_json::to_value(&request).expect("call request JSON"),
        );
        if self.script.disconnect_on_call {
            eprintln!("mock fixture disconnected during tools/call");
            std::process::exit(23);
        }
        if let Some(error) = &self.script.call_error {
            return Err(error.clone());
        }
        // Scripted MRTR challenges consume one call each, before the canned
        // results, from their own FIFO cursor.
        if let Some(challenge) = self
            .script
            .input_required
            .get(self.challenge_cursor.fetch_add(1, Ordering::SeqCst))
        {
            return Ok(mrtr_input_required(challenge));
        }
        if let Some(result) = &self.script.call_result {
            return Ok(result.clone().into());
        }
        // Resolve the result first so an unknown tool errors without delay.
        let text = match self.next_response(request.name.as_ref()) {
            Ok(text) => text,
            Err(msg) => return Err(ErrorData::invalid_params(msg, None)),
        };
        let delay = self.response_delay();
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        Ok(CallToolResult::success(vec![ContentBlock::text(text)]).into())
    }
}

/// One scripted MRTR challenge as a protocol `input_required` result: a
/// single confirm-style elicitation (empty schema) keyed by the script's
/// key, with the script's state echoed as the opaque `requestState` string.
fn mrtr_input_required(challenge: &MockInputRequired) -> CallToolResponse {
    let mut requests = rmcp::model::InputRequests::new();
    requests.insert(
        challenge.key.clone(),
        rmcp::model::InputRequest::Elicitation(rmcp::model::ElicitRequest::new(
            rmcp::model::ElicitRequestParams::FormElicitationParams {
                meta: None,
                message: challenge.message.clone(),
                requested_schema: rmcp::model::ElicitationSchema::new(Default::default()),
            },
        )),
    );
    // `Value::to_string` is the compact JSON encoding the protocol wants for
    // the opaque state string.
    let request_state = challenge
        .request_state
        .as_ref()
        .map(|state| state.to_string());
    rmcp::model::InputRequiredResult::new(Some(requests), request_state).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCRIPT: &str = r#"
tools:
  - name: read_file
    description: Read a file.
    call_template: "read {{ args.path }}"
  - name: run
    description: Run a command.
responses:
  - "file contents"
  - "command output"
fallback: "(done)"
"#;

    #[test]
    fn parses_tools_and_responses() {
        let server = MockMcpServer::from_script_str(SCRIPT).unwrap();
        let defs = server.tool_defs();
        assert_eq!(defs.len(), 2);
        assert_eq!(defs[0].name, "read_file");
        assert_eq!(
            defs[0].call_template.as_deref(),
            Some("read {{ args.path }}")
        );
        assert_eq!(defs[1].name, "run");
        assert_eq!(defs[1].call_template, None);
    }

    #[test]
    fn returns_responses_in_order_then_fallback() {
        let server = MockMcpServer::from_script_str(SCRIPT).unwrap();
        assert_eq!(server.next_response("read_file").unwrap(), "file contents");
        assert_eq!(server.next_response("run").unwrap(), "command output");
        // Exhausted -> fallback.
        assert_eq!(server.next_response("run").unwrap(), "(done)");
    }

    #[test]
    fn unknown_tool_is_an_error() {
        let server = MockMcpServer::from_script_str(SCRIPT).unwrap();
        let err = server.next_response("nope").unwrap_err();
        assert!(err.contains("unknown tool"), "got: {err}");
    }

    #[test]
    fn default_fallback_when_unspecified() {
        let server =
            MockMcpServer::from_script_str("tools:\n  - name: t\nresponses: []\n").unwrap();
        assert_eq!(
            server.next_response("t").unwrap(),
            "(no more scripted responses)"
        );
    }

    #[test]
    fn response_delay_defaults_to_zero_and_parses() {
        let server = MockMcpServer::from_script_str(SCRIPT).unwrap();
        assert!(server.response_delay().is_zero());

        let delayed = MockMcpServer::from_script_str(
            "tools:\n  - name: t\nresponses: []\nresponse_delay_ms: 250\n",
        )
        .unwrap();
        assert_eq!(delayed.response_delay().as_millis(), 250);
    }

    #[test]
    fn builds_tools_with_call_template_meta() {
        let server = MockMcpServer::from_script_str(SCRIPT).unwrap();
        let tools = server.build_tools();
        assert_eq!(tools.len(), 2);
        // read_file has a call_template -> _meta set; run does not.
        assert!(tools[0].meta.is_some());
        assert!(tools[1].meta.is_none());
    }

    #[test]
    fn tool_may_declare_its_own_input_schema() {
        let server = MockMcpServer::from_script_str(
            "tools:\n  - name: t\n    input_schema:\n      type: object\n      properties:\n        subId: {type: string}\n      required: [subId]\n",
        )
        .unwrap();
        let tools = server.build_tools();
        assert_eq!(
            Value::Object((*tools[0].input_schema).clone()),
            json!({"type": "object", "properties": {"subId": {"type": "string"}}, "required": ["subId"]})
        );
        let default = MockMcpServer::from_script_str(SCRIPT)
            .unwrap()
            .build_tools();
        assert_eq!(default[0].input_schema["additionalProperties"], json!(true));
    }
}
