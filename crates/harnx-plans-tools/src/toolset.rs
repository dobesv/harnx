use crate::script_schema;
use crate::server::handlers::{self, OperationContext};
use crate::server::params::*;
use crate::tool_templates;
use anyhow::Result;
use async_nats::jetstream::{self, kv};
use async_trait::async_trait;
use harnx_nats_common::connect::NatsConnection;
use harnx_nats_common::lazy_connection::LazyNatsConnection;
use harnx_toolset::{
    ToolInvocation, ToolInvocationContext, ToolInvokeError, ToolProgressKind, ToolSpec, Toolset,
};
use rmcp::model::Tool;
use rmcp::schemars::JsonSchema;
use serde_json::{Map, Value};
use std::any::TypeId;
use std::sync::{Arc, OnceLock};
use tokio_util::sync::CancellationToken;

/// Clones share the NATS connection and the plans store.
#[derive(Clone, Default)]
pub struct PlansToolset {
    connection: LazyNatsConnection,
    store: Arc<OnceLock<Arc<PlansStore>>>,
}

struct PlansStore {
    jetstream: jetstream::Context,
    store: kv::Store,
}

impl PlansToolset {
    /// Connect from `HARNX_NATS_*` on the first call.
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_nats_url(url: impl Into<String>) -> Self {
        Self::with_connection(LazyNatsConnection::with_url(url))
    }

    /// Reuse an open connection, such as the tool server's hosting client,
    /// instead of opening one on the first call.
    pub fn with_client(client: async_nats::Client, replicas: usize) -> Self {
        Self::with_connection(LazyNatsConnection::connected(NatsConnection {
            client,
            replicas,
        }))
    }

    fn with_connection(connection: LazyNatsConnection) -> Self {
        Self {
            connection,
            store: Arc::default(),
        }
    }

    /// The plans bucket, opened (and created or reconciled) once and reused
    /// after that. Doing it per call cost two `STREAM.INFO` round trips every
    /// time.
    ///
    /// `ensure_plans_bucket` logs and swallows a failed reconcile, so the
    /// store is kept only once its config shows what the reconcile aims for:
    /// message TTLs allowed and at least the configured replica count. Until
    /// then every call ensures the bucket again, as before. An error isn't
    /// kept either. Callers that arrive together before the first success
    /// each ensure the bucket (the connect itself is shared); that's
    /// idempotent. A bucket deleted by hand after this is cached isn't
    /// recreated until the process restarts.
    // qual:allow(iosp) — a cache hit returns before any await, and a miss
    // decides from the freshly opened store whether to keep it.
    async fn store(&self) -> Result<Arc<PlansStore>> {
        if let Some(store) = self.store.get() {
            return Ok(store.clone());
        }
        let connection = self.connection.get().await?;
        let jetstream = jetstream::new(connection.client.clone());
        let store =
            harnx_blob_store::plans::ensure_plans_bucket(&jetstream, connection.replicas).await?;
        let config = &store.stream.cached_info().config;
        let reconciled = config.allow_message_ttl && config.num_replicas >= connection.replicas;
        let store = Arc::new(PlansStore { jetstream, store });
        if reconciled {
            return Ok(self.store.get_or_init(|| store).clone());
        }
        Ok(store)
    }
}

fn input_schema<T: JsonSchema + 'static>() -> Value {
    if TypeId::of::<T>() == TypeId::of::<()>() {
        return serde_json::json!({"type": "object", "properties": {}});
    }
    Tool::new("schema", "schema", Map::new())
        .with_input_schema::<T>()
        .schema_as_json_value()
}

fn tool_kind(name: &str) -> ToolProgressKind {
    if name.starts_with("get_") || name.starts_with("list_") {
        ToolProgressKind::Read
    } else if name.starts_with("add_") || name.starts_with("update_") {
        ToolProgressKind::Edit
    } else if name.starts_with("delete_") {
        ToolProgressKind::Delete
    } else {
        ToolProgressKind::Other
    }
}

struct SpecDef<'a> {
    name: &'a str,
    description: &'a str,
    read_only: bool,
    template: &'a str,
}

fn spec<T: JsonSchema + 'static>(definition: SpecDef<'_>) -> ToolSpec {
    let SpecDef {
        name,
        description,
        read_only,
        template,
    } = definition;
    ToolSpec {
        cancellation_guarantee: Default::default(),
        name: name.to_string(),
        description: description.to_string(),
        input_schema: input_schema::<T>(),
        idempotent_hint: false,
        read_only_hint: read_only,
        timeout_secs: None,
        meta: None,
    }
    .with_call_template(template)
    .with_result_template(tool_templates::RESULT)
    .with_kind(tool_kind(name))
}

macro_rules! plan_tool_specs {
    ($( $params:ty : $name:literal, $read_only:literal, $template:ident, $description:literal $(, $output:path, $schema:path)?; )+) => {
        vec![$(
            spec::<$params>(SpecDef {
                name: $name,
                description: $description,
                read_only: $read_only,
                template: tool_templates::$template,
            })$(
                .with_script_output($output())
                .with_output_schema(if $name.starts_with("get_") { script_schema::getter_schema($schema()) } else { $schema() })
            )?,
        )+]
    };
}

#[async_trait]
impl Toolset for PlansToolset {
    fn name(&self) -> &str {
        "plans"
    }

    fn default_mcp_http_port(&self) -> u16 {
        3000
    }

    fn tools(&self) -> Vec<ToolSpec> {
        plan_tool_specs![
            ListPlansParams: "list_plans", true, LIST_PLANS_CALL,
                "List NATS-backed plans sorted by key. Defaults to the caller's session, or every session without a caller. Set owner to a session key or all_sessions: true for every session; owner and all_sessions: true conflict. limit defaults to 20, clamped to 1..100. Returns {items, next_cursor}; pass next_cursor as cursor with the same scope until null. Default 131072 serialized envelope bytes. auto, head_tail and outline fit whole-record prefixes with continuation, not textual cuts or outlines; error requires the ordinary page intact. Non-null head_lines/tail_lines are rejected; use getters.", script_schema::list_output, script_schema::list_plans_schema;
            AddPlanParams: "add_plan", false, ADD_PLAN_CALL,
                "Create a plan owned by the caller session. Returns its cid:plan URL.";
            GetPlanParams: "get_plan", true, GET_PLAN_CALL,
                "Read a plan by full cid:plan URL. Default 131072 serialized envelope bytes. Line controls select body only; overflow may return a tagged preview. Use on_overflow=error for complete-or-error reads. To read one section or search, use attachment_read on the same URL with view=outline, select or grep.", script_schema::document_output, script_schema::plan_schema;
            UpdatePlanParams: "update_plan", false, UPDATE_PLAN_CALL,
                "Update a plan by full cid:plan URL. Body edits use revision CAS.";
            DeletePlanParams: "delete_plan", false, DELETE_PLAN_CALL,
                "Delete a plan and all task/note documents by full cid:plan URL.";
            ListTasksParams: "list_tasks", true, LIST_TASKS_CALL,
                "List tasks for a full cid:plan URL sorted by key. limit defaults to 20, clamped to 1..100 task keys per page. Bodies are literal first-line previews capped at 200 Unicode scalar values; use get_task for full bodies. Status (default open; all disables) and tag filters apply within each key page, so items may be empty even with more pages. Returns {items, next_cursor}; pass next_cursor as cursor with the same plan and filters until null. Default 131072 serialized envelope bytes. auto, head_tail and outline fit whole-record prefixes with continuation, not textual cuts or outlines; error requires the ordinary page intact. Non-null head_lines/tail_lines are rejected; use getters.", script_schema::list_output, script_schema::list_tasks_schema;
            AddTaskParams: "add_task", false, ADD_TASK_CALL,
                "Create a task in a plan. Dependencies must be task URLs.";
            GetTaskParams: "get_task", true, GET_TASK_CALL,
                "Read a task. Plan and task ID parameters are full cid:plan URLs. Default 16384 serialized envelope bytes. Line controls select body only; overflow may return a tagged preview. Use on_overflow=error for complete-or-error reads. To read one section or search, use attachment_read on the same URL with view=outline, select or grep.", script_schema::document_output, script_schema::task_schema;
            UpdateTaskParams: "update_task", false, UPDATE_TASK_CALL,
                "Update a task by full item URL using revision CAS.";
            DeleteTaskParams: "delete_task", false, DELETE_TASK_CALL,
                "Delete a task by full item URL.";
            ListNotesParams: "list_notes", true, LIST_NOTES_CALL,
                "List notes for a full cid:plan URL sorted by key. Each item has its summary's first line and a null body or, without a summary, the literal first body line; both are capped at 200 Unicode scalar values. Use get_note with the note URL to read the full body. limit defaults to 20, clamped to 1..100. Returns {items, next_cursor}; pass next_cursor as cursor with the same plan until null. Default 131072 serialized envelope bytes. auto, head_tail and outline fit whole-record prefixes with continuation, not textual cuts or outlines; error requires the ordinary page intact. Non-null head_lines/tail_lines are rejected; use getters.", script_schema::list_output, script_schema::list_notes_schema;
            AddNoteParams: "add_note", false, ADD_NOTE_CALL,
                "Create a note in a plan using an optional bare note ID or full note URL belonging to the plan, and return its full item URL.";
            GetNoteParams: "get_note", true, GET_NOTE_CALL,
                "Read a note using a bare note ID or full note URL belonging to the supplied plan. Default 16384 serialized envelope bytes. Line controls select body only; overflow may return a tagged preview. Use on_overflow=error for complete-or-error reads. To read one section or search, use attachment_read on the note URL with view=outline, select or grep.", script_schema::document_output, script_schema::note_schema;
            UpdateNoteParams: "update_note", false, UPDATE_NOTE_CALL,
                "Update a note using a bare note ID or full note URL belonging to the supplied plan, using revision CAS.";
            DeleteNoteParams: "delete_note", false, DELETE_NOTE_CALL,
                "Delete a note using a bare note ID or full note URL belonging to the supplied plan.";
        ]
    }

    async fn invoke(
        &self,
        tool: &str,
        args: Value,
        cancel: CancellationToken,
    ) -> Result<Value, ToolInvokeError> {
        self.invoke_with_context(ToolInvocation {
            tool: tool.to_string(),
            args,
            context: ToolInvocationContext::default(),
            cancel,
        })
        .await
    }

    async fn invoke_with_context(
        &self,
        invocation: ToolInvocation,
    ) -> Result<Value, ToolInvokeError> {
        if invocation.tool == "add_plan" && invocation.context.invoking_session.is_none() {
            let result = rmcp::model::CallToolResult::error(vec![rmcp::model::ContentBlock::text(
                "caller session identity required to create plan",
            )]);
            return serde_json::to_value(result).map_err(|error| {
                ToolInvokeError::Fatal(format!("serialize plans result: {error}"))
            });
        }
        let plans = self
            .store()
            .await
            .map_err(|error| ToolInvokeError::Recoverable(error.to_string()))?;
        handlers::invoke(
            OperationContext {
                store: &plans.store,
                jetstream: &plans.jetstream,
                caller: invocation.context.invoking_session.as_ref(),
                structured_result: invocation.context.wants_structured_result(),
            },
            &invocation.tool,
            invocation.args,
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exposes_all_plan_tools_with_kinds() {
        let tools = PlansToolset::new().tools();
        assert_eq!(tools.len(), 15);
        assert!(tools
            .iter()
            .all(|tool| tool.input_schema["type"] == "object"));
        assert_eq!(tools[0].kind(), Some(ToolProgressKind::Read));
        assert_eq!(tools[1].kind(), Some(ToolProgressKind::Edit));
        assert_eq!(tools[4].kind(), Some(ToolProgressKind::Delete));
        for name in ["get_note", "update_note", "delete_note"] {
            let description = &tools
                .iter()
                .find(|tool| tool.name == name)
                .unwrap()
                .description;
            assert!(
                description.contains("bare note ID"),
                "{name}: {description}"
            );
            assert!(
                description.contains("full note URL"),
                "{name}: {description}"
            );
        }
    }

    #[test]
    fn only_read_tools_declare_script_output() {
        for tool in PlansToolset::new().tools() {
            let read_tool = tool.name.starts_with("get_") || tool.name.starts_with("list_");
            assert_eq!(tool.script_output().is_some(), read_tool, "{}", tool.name);
            assert_eq!(tool.output_schema().is_some(), read_tool, "{}", tool.name);
        }
    }

    #[test]
    fn list_schemas_advertise_scope_and_pagination() {
        for name in ["list_plans", "list_tasks", "list_notes"] {
            let tools = PlansToolset::new().tools();
            let tool = tools.iter().find(|tool| tool.name == name).unwrap();
            let properties = &tool.input_schema["properties"];
            for param in ["limit", "cursor"] {
                assert!(properties.get(param).is_some(), "{name}: {properties}");
            }
            let limit = properties["limit"]["description"].as_str().unwrap();
            assert!(limit.contains("20") && limit.contains("1..100"));
            assert!(tool.description.contains("{items, next_cursor}"));
            if name == "list_plans" {
                assert_eq!(properties["all_sessions"]["default"], false);
                assert!(properties["owner"]["description"]
                    .as_str()
                    .unwrap()
                    .contains("caller's session"));
            }
        }
    }

    #[test]
    fn plan_schemas_expose_one_parameter_per_body_edit() {
        let tools = PlansToolset::new().tools();
        let properties = |name: &str| {
            tools
                .iter()
                .find(|tool| tool.name == name)
                .expect("tool exists")
                .input_schema["properties"]
                .clone()
        };
        let add = properties("add_plan");
        assert!(add.get("content").is_some());
        assert!(add.get("body").is_none());
        let update = properties("update_plan");
        assert!(update.get("replace_content").is_some());
        assert!(update.get("content").is_none());
    }

    #[test]
    fn plan_schemas_advertise_canonical_issue_metadata_only() {
        for tool in PlansToolset::new()
            .tools()
            .iter()
            .filter(|tool| matches!(tool.name.as_str(), "add_plan" | "update_plan"))
        {
            let schema = &tool.input_schema;
            let properties = &schema["properties"];
            assert!(properties.get("parent_issue").is_none(), "{schema}");
            assert_eq!(schema["additionalProperties"], false);
            for (name, kind) in [("github_issue", "integer"), ("external_task_url", "string")] {
                let property = &properties[name];
                let types = property["type"].as_array().expect("nullable field type");
                assert!(types.contains(&serde_json::json!(kind)), "{property}");
                assert!(types.contains(&serde_json::json!("null")), "{property}");
                assert!(property["description"].as_str().is_some());
                assert!(!schema["required"]
                    .as_array()
                    .unwrap()
                    .contains(&serde_json::json!(name)));
            }
            assert!(properties["github_issue"]["description"]
                .as_str()
                .unwrap()
                .contains("github_owner_repo"));
        }
    }
}

#[cfg(test)]
mod read_contract_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn exactly_six_schemas_expose_read_controls_and_typed_script_previews() {
        let tools = PlansToolset::new().tools();
        let mut reads = 0;
        let mut mutations = 0;
        for tool in tools {
            let read = tool.name.starts_with("get_") || tool.name.starts_with("list_");
            let properties = &tool.input_schema["properties"];
            for field in [
                "max_output_bytes",
                "head_lines",
                "tail_lines",
                "on_overflow",
            ] {
                assert_eq!(
                    properties.get(field).is_some(),
                    read,
                    "{}.{field}",
                    tool.name
                );
            }
            if !read {
                mutations += 1;
                continue;
            }
            reads += 1;
            assert_eq!(tool.input_schema["additionalProperties"], false);
            assert_eq!(properties["max_output_bytes"]["minimum"], 1);
            for field in ["head_lines", "tail_lines"] {
                assert_eq!(properties[field]["minimum"], 0);
            }
            assert_eq!(
                properties["on_overflow"]["enum"],
                json!(["auto", "head_tail", "outline", "error", null])
            );
            let schema = tool.output_schema().unwrap();
            if tool.name.starts_with("get_") {
                assert_eq!(schema["oneOf"].as_array().unwrap().len(), 2);
                assert_eq!(schema["oneOf"][0]["properties"]["body"]["type"], "string");
                assert_eq!(
                    schema["oneOf"][1]["required"],
                    json!(["status", "preview", "recovery"])
                );
                assert_eq!(
                    schema["oneOf"][1]["properties"]["status"]["const"],
                    "preview"
                );
            } else {
                assert!(tool.description.contains("whole-record prefixes"));
                assert!(tool
                    .description
                    .contains("head_lines/tail_lines are rejected"));
                if tool.name != "list_plans" {
                    assert!(schema["properties"]["items"]["items"]["properties"]["body"]
                        ["description"]
                        .as_str()
                        .unwrap()
                        .contains("200 Unicode scalar values"));
                }
            }
        }
        assert_eq!((reads, mutations), (6, 9));
    }
}
