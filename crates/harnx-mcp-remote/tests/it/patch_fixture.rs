//! Upstream pieces the proxy and native message-patch tests share: a log of
//! what a mock upstream received, and the `lookup` and `mrtr_probe` tools.

use std::sync::{Arc, Mutex};

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ErrorData,
    ListToolsResult, Tool,
};
use serde_json::{json, Map, Value};

#[derive(Default)]
struct Log {
    list_cursors: Vec<Option<String>>,
    calls: Vec<Value>,
}

/// What a mock upstream received: the cursor of every `tools/list` request
/// and the raw params of every `tools/call`, in order.
#[derive(Clone, Default)]
pub struct Recorder(Arc<Mutex<Log>>);

impl Recorder {
    pub fn record_list(&self, cursor: Option<String>) {
        self.0
            .lock()
            .expect("recorder lock")
            .list_cursors
            .push(cursor);
    }

    pub fn record_call(&self, request: &CallToolRequestParams) {
        let params = serde_json::to_value(request).expect("call params JSON");
        self.0.lock().expect("recorder lock").calls.push(params);
    }

    /// The cursor of every `tools/list` request (`None` for the first page).
    pub fn list_cursors(&self) -> Vec<Option<String>> {
        self.0.lock().expect("recorder lock").list_cursors.clone()
    }

    /// The recorded `tools/call` params of one tool.
    pub fn calls_of(&self, tool: &str) -> Vec<Value> {
        self.0
            .lock()
            .expect("recorder lock")
            .calls
            .iter()
            .filter(|call| call["name"] == tool)
            .cloned()
            .collect()
    }
}

/// The `lookup` tool's input schema: `subId` is the field a schema patch
/// hides from the model and a call patch injects.
pub fn lookup_schema() -> Map<String, Value> {
    json!({
        "type": "object",
        "properties": {
            "q": { "type": "string" },
            "subId": { "type": "string" },
        },
    })
    .as_object()
    .cloned()
    .expect("object schema")
}

pub fn lookup_tool() -> Tool {
    Tool::new(
        "lookup",
        "Look something up for a subscription",
        Arc::new(lookup_schema()),
    )
}

/// The `lookup` result names the `subId` the call carried.
pub fn lookup_result(request: &CallToolRequestParams) -> CallToolResponse {
    let sub_id = request
        .arguments
        .as_ref()
        .and_then(|arguments| arguments.get("subId"))
        .and_then(Value::as_str)
        .unwrap_or("none");
    CallToolResult::success(vec![ContentBlock::text(format!("lookup:{sub_id}"))]).into()
}

/// The `mrtr_probe` tool: an MRTR `input_required` challenge first, then a
/// completed result once the call carries input responses.
pub fn mrtr_probe(request: &CallToolRequestParams) -> CallToolResponse {
    if request.input_responses.is_some() {
        return CallToolResult::success(vec![ContentBlock::text("mrtr:done")]).into();
    }
    let mut requests = rmcp::model::InputRequests::new();
    requests.insert(
        "confirm".to_string(),
        rmcp::model::InputRequest::Elicitation(rmcp::model::ElicitRequest::new(
            rmcp::model::ElicitRequestParams::FormElicitationParams {
                meta: None,
                message: "Confirm the probe".to_string(),
                requested_schema: rmcp::model::ElicitationSchema::new(Default::default()),
            },
        )),
    );
    rmcp::model::InputRequiredResult::new(Some(requests), Some(r#"{"step":1}"#.to_string())).into()
}

/// One page of `tools` for `cursor`, `page_size` tools per page; the cursor
/// is `page-<index of the page's first tool>`.
pub fn tools_page(
    tools: Vec<Tool>,
    cursor: Option<&str>,
    page_size: usize,
) -> Result<ListToolsResult, ErrorData> {
    let start = match cursor {
        None => 0,
        Some(cursor) => cursor
            .strip_prefix("page-")
            .and_then(|start| start.parse::<usize>().ok())
            .filter(|start| *start < tools.len())
            .ok_or_else(|| ErrorData::invalid_params("unknown tools/list cursor", None))?,
    };
    let end = (start + page_size).min(tools.len());
    let mut page = ListToolsResult::with_all_items(tools[start..end].to_vec());
    page.next_cursor = (end < tools.len()).then(|| format!("page-{end}"));
    Ok(page)
}
