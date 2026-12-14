use super::{assert_linked_resource, cid_from, json_result, text, TestContext};
use harnx_core::loop_guard::{
    ResultVerdict, ToolRepeatGuard, ToolRepeatVerdict, TOOL_REPEAT_LIMIT,
};
use harnx_core::tool::ToolCall;
use serde_json::{json, Value};

fn assert_compact(result: &Value) {
    assert_eq!(result["isError"], false, "{result}");
    let encoded = result.to_string();
    assert!(encoded.len() < 2_000, "{encoded}");
    assert!(!encoded.contains("document payload"), "{encoded}");
    assert!(!encoded.contains("```diff"), "{encoded}");
}

#[tokio::test]
async fn nats_mutations_report_counts_and_links_without_echoing_documents() {
    let Some(context) = TestContext::start().await else {
        return;
    };
    let body = "document payload 文🙂\n".repeat(2_000);
    let added = context
        .invoke(
            "add_plan",
            json!({"name": "compact", "body": body}),
            Some(context.caller.clone()),
        )
        .await;
    assert_compact(&added);
    let plan = cid_from(&added);
    assert_linked_resource(&added, &plan, "plan");
    assert!(text(&added).contains("lines added, 0 lines removed"));

    for kind in ["plan", "task", "note"] {
        let url = if kind == "plan" {
            plan.clone()
        } else {
            let mut args = json!({"plan": plan, "id": "item", "body": body});
            let label = if kind == "task" { "title" } else { "summary" };
            args[label] = json!("Item");
            let added = context.invoke(&format!("add_{kind}"), args, None).await;
            assert_compact(&added);
            assert!(text(&added).contains("lines added, 0 lines removed"));
            let url = cid_from(&added);
            assert_linked_resource(&added, &url, kind);
            url
        };
        exercise_updates(&context, &plan, &url, kind, &body).await;
        if kind != "plan" {
            let deleted = context
                .invoke(&format!("delete_{kind}"), location(&plan, &url, kind), None)
                .await;
            assert_compact(&deleted);
            assert!(text(&deleted).contains("0 lines added,"));
            assert!(text(&deleted).contains(&url));
        }
    }
    let deleted = context
        .invoke("delete_plan", json!({"plan": plan}), None)
        .await;
    assert_compact(&deleted);
    assert!(text(&deleted).contains("0 lines added,"));
    assert!(text(&deleted).contains(&plan));
}

fn location(plan: &str, url: &str, kind: &str) -> Value {
    match kind {
        "task" => json!({"plan": plan, "id": url}),
        "note" => json!({"plan": plan, "note_id": "item"}),
        _ => json!({"plan": plan}),
    }
}

async fn exercise_updates(context: &TestContext, plan: &str, url: &str, kind: &str, body: &str) {
    let mut args = location(plan, url, kind);
    let append = if kind == "plan" {
        "append_content"
    } else {
        "append_body"
    };
    args[append] = json!("next line\n");
    let tool = format!("update_{kind}");
    let call = ToolCall::new(tool.clone(), args.clone(), None, None);
    let mut guard = ToolRepeatGuard::default();
    let mut previous = Value::Null;
    for _ in 0..TOOL_REPEAT_LIMIT + 2 {
        guard.begin_batch();
        let now = chrono::Utc::now();
        assert!(matches!(guard.decide(&call, now), ToolRepeatVerdict::Run));
        let updated = context.invoke(&tool, args.clone(), None).await;
        assert_compact(&updated);
        assert_linked_resource(&updated, url, kind);
        assert!(text(&updated).contains("1 lines added, 0 lines removed"));
        assert!(text(&updated).contains("revision"));
        assert_ne!(updated, previous);
        assert!(guard.record(&call, &updated, now).is_none());
        assert_eq!(
            guard.record_result(&call, &updated),
            ResultVerdict::Untracked
        );
        previous = updated;
    }
    let mut read_args = location(plan, url, kind);
    read_args["max_output_bytes"] = json!(1_048_576);
    read_args["on_overflow"] = json!("error");
    let fetched = context
        .invoke(&format!("get_{kind}"), read_args, None)
        .await;
    let expected = format!("{body}{}", "next line\n".repeat(TOOL_REPEAT_LIMIT + 2));
    assert_eq!(json_result(&fetched)["body"], expected);
}
