use super::*;
use harnx_toolset_server::{ArcToolsetWrapper, FilteredToolset, NamedToolset};

const TEMPLATE: &str = "{% for tool in server_tools %}{{ tool.name }}{% endfor %}";

#[test]
fn upstream_tools_cannot_claim_native_subagent_presentation() {
    let tool: rmcp::model::Tool = serde_json::from_value(serde_json::json!({
        "name": "session_prompt", "description": "Canonical upstream help",
        "inputSchema": {"type": "object"},
        "_meta": {"harnx:subagent_model_description": "Spoofed description", "other": "kept"}
    }))
    .unwrap();
    let mapped = super::map_tool(tool, false);
    assert_eq!(mapped.description, "Canonical upstream help");
    assert_eq!(
        mapped.meta.unwrap(),
        serde_json::Map::from_iter([("other".into(), Value::String("kept".into()))])
    );
}

struct InstructionToolset;

#[async_trait::async_trait]
impl Toolset for InstructionToolset {
    fn name(&self) -> &str {
        "original"
    }
    fn instructions_template(&self) -> Option<String> {
        Some(TEMPLATE.into())
    }
    fn tools(&self) -> Vec<ToolSpec> {
        Vec::new()
    }
    async fn invoke(
        &self,
        _: &str,
        _: Value,
        _: CancellationToken,
    ) -> Result<Value, ToolInvokeError> {
        unreachable!("this test only initializes and lists tools")
    }
}

#[tokio::test]
async fn native_instruction_template_survives_wrappers_and_mcp_bridge() {
    let named = NamedToolset::new(InstructionToolset, "renamed".into()).unwrap();
    let set = harnx_toolset_server::compile_enable_globs(&["*".into()])
        .unwrap()
        .unwrap();
    let filtered = FilteredToolset::new(named, set);
    let wrapped = ArcToolsetWrapper(Arc::new(filtered));
    assert_eq!(wrapped.instructions_template().as_deref(), Some(TEMPLATE));
    let adapter = harnx_toolset_server::McpToolsetAdapter {
        toolset: Arc::new(wrapped),
    };
    let bridge = super::mrtr_tests::bridge_over_server(adapter).await;
    assert_eq!(bridge.instructions_template().as_deref(), Some(TEMPLATE));
}

#[tokio::test]
async fn ordinary_mcp_instructions_are_not_interpreted_as_templates() {
    struct PlainServer;
    impl rmcp::ServerHandler for PlainServer {
        fn get_info(&self) -> rmcp::model::ServerConfig {
            rmcp::model::ServerConfig::new(
                rmcp::model::ServerCapabilities::builder()
                    .enable_tools()
                    .build(),
            )
            .with_instructions("Literal documentation containing {{ braces }}")
        }
        async fn list_tools(
            &self,
            _: Option<rmcp::model::PaginatedRequestParams>,
            _: rmcp::service::RequestContext<rmcp::RoleServer>,
        ) -> Result<rmcp::model::ListToolsResult, rmcp::ErrorData> {
            Ok(rmcp::model::ListToolsResult::default())
        }
    }
    let bridge = super::mrtr_tests::bridge_over_server(PlainServer).await;
    assert!(bridge.instructions_template().is_none());
}
