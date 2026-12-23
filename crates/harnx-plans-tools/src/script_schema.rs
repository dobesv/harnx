//! Script output fields for plan, task, and note reads, shown by `help`.

use harnx_toolset::{output_field, output_nullable_field, ScriptOutput};
use serde_json::{json, Value};

pub(crate) fn document_output() -> ScriptOutput {
    ScriptOutput {
        summary: Some("the selected document as JSON, or a tagged preview on overflow".to_string()),
        ..ScriptOutput::default()
    }
}

pub(crate) fn list_output() -> ScriptOutput {
    ScriptOutput {
        summary: Some("one page of matching items as JSON".to_string()),
        ..ScriptOutput::default()
    }
}

pub(crate) fn plan_schema() -> Value {
    let mut properties = plan_metadata_properties();
    properties["body"] = output_field(
        "string",
        "Markdown body after optional literal line selection",
    );
    properties["task_ids"] = string_array("canonical URLs of tasks in the plan");
    properties["note_ids"] = string_array("canonical URLs of notes in the plan");
    json!({"type": "object", "properties": properties})
}

fn plan_metadata_properties() -> Value {
    json!({
        "id": output_field("string", "canonical plan URL"),
        "title": output_nullable_field("string", "plan title"),
        "summary": output_nullable_field("string", "short description of the plan"),
        "author": output_nullable_field("string", "plan author"),
        "assignee": output_nullable_field("string", "who is assigned to the plan"),
        "executor": output_nullable_field("string", "agent designated to execute the plan"),
        "git_branch": output_nullable_field("string", "Git branch associated with the plan"),
        "github_owner_repo": output_nullable_field("string", "GitHub repository as owner/repo"),
        "github_issue": output_nullable_field("integer", "GitHub issue number"),
        "external_task_url": output_nullable_field("string", "URL of the task in an external tracker"),
        "created_at": output_field("string", "creation timestamp"),
        "updated_at": output_nullable_field("string", "last update timestamp"),
    })
}

pub(crate) fn list_plans_schema() -> Value {
    let mut properties = plan_metadata_properties();
    properties["task_count"] = output_field("integer", "number of tasks in the plan");
    properties["note_count"] = output_field("integer", "number of notes in the plan");
    page_schema(
        json!({"type": "object", "properties": properties}),
        "plan metadata and task and note counts",
    )
}

pub(crate) fn list_tasks_schema() -> Value {
    let mut item = task_schema();
    item["properties"]["body"]["description"] = json!("Literal first body line, capped at 200 Unicode scalar values; use get_task for the full body");
    page_schema(
        item,
        "task summaries matching the filters within this page of keys",
    )
}

pub(crate) fn list_notes_schema() -> Value {
    let mut item = note_schema();
    item["properties"]["summary"]["description"] =
        json!("First summary line, capped at 200 Unicode scalar values");
    item["properties"]["body"] = output_nullable_field(
        "string",
        "null when the note has a summary; otherwise the literal first body line, capped at 200 Unicode scalar values. Use get_note for the full body",
    );
    page_schema(
        item,
        "note summaries, or body previews for notes without one",
    )
}

fn page_schema(item: Value, description: &str) -> Value {
    json!({
        "type": "object",
        "properties": {
            "items": {"type": "array", "items": item, "description": description},
            "next_cursor": output_nullable_field(
                "string",
                "opaque cursor for the next page with the same scope and filters, or null at the end",
            ),
        },
    })
}

pub(crate) fn note_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": output_field("string", "canonical note URL"),
            "summary": output_nullable_field("string", "short description of the note"),
            "author": output_nullable_field("string", "note author"),
            "created_at": output_field("string", "creation timestamp"),
            "updated_at": output_nullable_field("string", "last update timestamp"),
            "body": output_field("string", "Markdown body after optional literal line selection"),
        },
    })
}

pub(crate) fn task_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": output_field("string", "canonical task URL"),
            "title": output_field("string", "task title"),
            "summary": output_nullable_field("string", "short description of the task"),
            "author": output_nullable_field("string", "task author"),
            "assignee": output_nullable_field("string", "who is assigned to the task"),
            "executor": output_nullable_field("string", "agent designated to execute the task"),
            "tags": string_array("tags assigned to the task"),
            "plan": output_field("string", "canonical URL of the containing plan"),
            "status": output_field("string", "current task status"),
            "created_at": output_field("string", "creation timestamp"),
            "updated_at": output_nullable_field("string", "last update timestamp"),
            "dependencies": string_array("canonical URLs of prerequisite tasks"),
            "body": output_field("string", "Markdown body after optional literal line selection"),
        },
    })
}

fn string_array(description: &str) -> Value {
    json!({
        "type": "array",
        "items": { "type": "string" },
        "description": description,
    })
}

/// The top-level properties also feed script `help`; oneOf distinguishes a
/// complete document from a preview without changing the body's string type.
pub(crate) fn getter_schema(mut document: Value) -> Value {
    let mut properties = document["properties"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    let required: Vec<_> = properties.keys().cloned().collect();
    document["required"] = json!(required);
    document["additionalProperties"] = json!(false);
    let preview = json!({
        "type": "object",
        "properties": {
            "status": {"type": "string", "const": "preview", "description": "preview, never a complete document"},
            "preview": output_field("string", "bounded outline or head/tail preview, not document data"),
            "recovery": output_field("string", "getter retry with original IDs, sufficient budget and on_overflow=error"),
        },
        "required": ["status", "preview", "recovery"],
        "additionalProperties": false,
    });
    if let Some(fields) = preview["properties"].as_object() {
        for (name, field) in fields {
            if name == "status" {
                if let Some(task_status) = properties.get_mut(name) {
                    task_status["description"] = json!(
                        "current task status for complete tasks, or \"preview\" for overflow previews"
                    );
                } else {
                    properties.insert(
                        name.clone(),
                        output_field("string", "\"preview\" for overflow previews"),
                    );
                }
            } else {
                properties.insert(name.clone(), field.clone());
            }
        }
    }
    json!({"type": "object", "properties": properties, "oneOf": [document, preview]})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_getter_schema_accepts_complete_status_and_tagged_preview() {
        let schema = getter_schema(task_schema());
        let complete_task = json!({
            "id": "cid:plan:owner/plan/tasks/task",
            "title": "Task",
            "summary": null,
            "author": null,
            "assignee": null,
            "executor": null,
            "tags": [],
            "plan": "cid:plan:owner/plan",
            "status": "IN_PROGRESS",
            "created_at": "2026-12-11T00:00:00Z",
            "updated_at": null,
            "dependencies": [],
            "body": "Complete task body",
        });
        let preview = json!({
            "status": "preview",
            "preview": "Bounded task preview",
            "recovery": "Retry get_task with a larger budget",
        });
        let validator = jsonschema::validator_for(&schema).expect("valid getter schema");
        let complete_validator =
            jsonschema::validator_for(&schema["oneOf"][0]).expect("valid complete-document schema");
        let preview_validator =
            jsonschema::validator_for(&schema["oneOf"][1]).expect("valid preview schema");

        assert!(validator.is_valid(&complete_task));
        assert!(complete_validator.is_valid(&complete_task));
        assert!(!preview_validator.is_valid(&complete_task));
        assert!(validator.is_valid(&preview));
        assert!(preview_validator.is_valid(&preview));
        assert!(!complete_validator.is_valid(&preview));
        assert_eq!(
            schema["properties"]["status"]["description"],
            "current task status for complete tasks, or \"preview\" for overflow previews"
        );
        assert!(schema["properties"]["status"].get("const").is_none());
        assert_eq!(
            schema["oneOf"][0]["properties"]["status"]["description"],
            "current task status"
        );
        assert_eq!(
            schema["oneOf"][1]["properties"]["status"]["const"],
            "preview"
        );
    }
    #[test]
    fn getter_schema_separates_preview_from_complete_string_body() {
        for document in [plan_schema(), task_schema(), note_schema()] {
            let schema = getter_schema(document.clone());
            assert_eq!(schema["oneOf"][0]["properties"], document["properties"]);
            assert_eq!(
                schema["oneOf"][1]["properties"]["status"]["const"],
                "preview"
            );
            assert_eq!(schema["properties"]["body"]["type"], "string");
        }
    }

    #[test]
    fn document_output_maps_the_whole_object() {
        assert_eq!(
            serde_json::to_value(document_output()).expect("serialize script output"),
            json!({"summary": "the selected document as JSON, or a tagged preview on overflow"}),
        );
    }

    #[test]
    fn list_output_maps_the_whole_page() {
        assert_eq!(
            serde_json::to_value(list_output()).expect("serialize script output"),
            json!({"summary": "one page of matching items as JSON"}),
        );
    }

    #[test]
    fn list_schemas_describe_pages_and_their_item_shapes() {
        let plans = list_plans_schema();
        let tasks = list_tasks_schema();
        let notes = list_notes_schema();
        for page in [&plans, &tasks, &notes] {
            assert_eq!(page["type"], "object");
            let properties = &page["properties"];
            assert_eq!(properties["items"]["type"], "array");
            assert_eq!(properties["items"]["items"]["type"], "object");
            assert_eq!(properties["next_cursor"]["type"], json!(["string", "null"]));
        }

        let plan_summary = plans["properties"]["items"]["items"]["properties"]
            .as_object()
            .expect("plan summary properties");
        assert_eq!(plan_summary.len(), 14);
        for field in ["task_count", "note_count"] {
            assert_eq!(plan_summary[field]["type"], "integer");
        }
        for field in ["body", "task_ids", "note_ids"] {
            assert!(!plan_summary.contains_key(field));
        }
        let mut task = tasks["properties"]["items"]["items"].clone();
        assert!(task["properties"]["body"]["description"]
            .as_str()
            .unwrap()
            .contains("get_task"));
        task["properties"]["body"] = task_schema()["properties"]["body"].clone();
        assert_eq!(task, task_schema());
        let mut note = notes["properties"]["items"]["items"].clone();
        assert_eq!(
            note["properties"]["body"]["type"],
            json!(["string", "null"])
        );
        for field in ["summary", "body"] {
            note["properties"][field] = note_schema()["properties"][field].clone();
        }
        assert_eq!(note, note_schema());
    }

    #[test]
    fn document_schemas_describe_nullable_metadata_and_string_arrays() {
        let plan = plan_schema();
        let note = note_schema();
        let task = task_schema();
        for schema in [&plan, &note, &task] {
            assert_eq!(schema["type"], "object");
            assert_eq!(schema["properties"]["body"]["type"], "string");
            assert_eq!(
                schema["properties"]["updated_at"]["type"],
                json!(["string", "null"]),
            );
        }
        assert_eq!(
            plan["properties"]["github_issue"]["type"],
            json!(["integer", "null"])
        );
        assert_eq!(
            note["properties"]["summary"]["type"],
            json!(["string", "null"])
        );
        assert_eq!(task["properties"]["title"]["type"], "string");
        for property in ["task_ids", "note_ids"] {
            assert_string_array(&plan["properties"][property]);
        }
        for property in ["tags", "dependencies"] {
            assert_string_array(&task["properties"][property]);
        }
    }

    fn assert_string_array(property: &Value) {
        assert_eq!(property["type"], "array");
        assert_eq!(property["items"]["type"], "string");
    }
}
