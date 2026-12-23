use super::oversized_read::{data, invoke, size};
use super::{assert_error, cid_from, create_plan, TestContext};
use serde_json::{json, Value};

#[tokio::test]
async fn nats_list_prefixes_account_for_escaping_cursor_overhead_and_terminal_pages() {
    let context = TestContext::start()
        .await
        .expect("installed pinned nats-server required");
    let (plan, task_ids, note_ids, plan_ids) = seed_prefix_fixture(&context).await;
    for scripted in [false, true] {
        for (tool, args, expected, baseline_limit) in [
            (
                "list_tasks",
                json!({"plan": plan, "tag": "keep"}),
                &task_ids,
                2,
            ),
            ("list_notes", json!({"plan": plan}), &note_ids, 1),
            ("list_plans", json!({}), &plan_ids, 1),
        ] {
            let case = ListCase {
                tool,
                args,
                expected: expected.clone(),
                baseline_limit,
            };
            assert_prefix_case(&context, &case, scripted).await;
        }
    }
}

#[tokio::test]
async fn nats_filtered_empty_and_short_pages_preserve_scan_cursor_when_nothing_withheld() {
    let context = TestContext::start()
        .await
        .expect("installed pinned nats-server required");
    let plan = create_plan(&context, "Filtered scan").await;
    for id in ["a", "b", "c", "d"] {
        context.invoke("add_task", json!({"plan": plan, "id": id, "title": id, "status": if id == "b" {"open"} else {"closed"}}), None).await;
    }
    for scripted in [false, true] {
        for limit in [1, 3] {
            let args = json!({"plan": plan, "limit": limit});
            let ordinary = invoke(&context, "list_tasks", args.clone(), scripted).await;
            let page = data(&ordinary, scripted);
            assert_eq!(
                page["items"].as_array().unwrap().len(),
                if limit == 1 { 0 } else { 1 }
            );
            assert!(page["next_cursor"].is_string());
            for mode in ["auto", "head_tail", "outline", "error"] {
                let mut bounded = args.clone();
                bounded["max_output_bytes"] = json!(size(&ordinary));
                bounded["on_overflow"] = json!(mode);
                assert_eq!(
                    invoke(&context, "list_tasks", bounded.clone(), scripted).await,
                    ordinary
                );
                bounded["cursor"] = page["next_cursor"].clone();
                bounded["limit"] = json!(100);
                bounded["max_output_bytes"] = json!(131_072);
                let remaining = data(
                    &invoke(&context, "list_tasks", bounded, scripted).await,
                    scripted,
                );
                assert_eq!(
                    remaining["items"].as_array().unwrap().len(),
                    if limit == 1 { 1 } else { 0 }
                );
                assert!(remaining["next_cursor"].is_null());
            }
        }
    }
}

#[tokio::test]
async fn nats_all_list_defaults_are_131072_and_error_pages_never_shrink() {
    let context = TestContext::start()
        .await
        .expect("installed pinned nats-server required");
    let plan = create_plan(&context, "List default").await;
    seed_large_summaries(&context, &plan).await;
    for scripted in [false, true] {
        for tool in ["list_plans", "list_tasks", "list_notes"] {
            let args = if tool == "list_plans" {
                json!({})
            } else {
                json!({"plan": plan})
            };
            let implicit = invoke(&context, tool, args.clone(), scripted).await;
            assert!(size(&implicit) <= 131_072);
            assert!(data(&implicit, scripted)["next_cursor"].is_string());
            let mut explicit = args.clone();
            explicit["max_output_bytes"] = json!(131_072);
            assert_eq!(invoke(&context, tool, explicit, scripted).await, implicit);
            let mut strict = args.clone();
            strict["on_overflow"] = json!("error");
            assert_error(
                &invoke(&context, tool, strict.clone(), scripted).await,
                "max_output_bytes=131072",
            );
            strict["max_output_bytes"] = json!(1_000_000);
            assert!(
                data(&invoke(&context, tool, strict, scripted).await, scripted)["next_cursor"]
                    .is_null()
            );
            for mode in ["auto", "head_tail", "outline", "error"] {
                let mut tiny = args.clone();
                tiny["max_output_bytes"] = json!(1);
                tiny["on_overflow"] = json!(mode);
                let result = invoke(&context, tool, tiny, scripted).await;
                assert_error(&result, "Output overflow");
                assert!(size(&result) < 2_000);
            }
        }
    }
}

struct ListCase {
    tool: &'static str,
    args: Value,
    expected: Vec<String>,
    baseline_limit: u64,
}

async fn assert_prefix_case(context: &TestContext, case: &ListCase, scripted: bool) {
    let (tool, args, expected, baseline_limit) =
        (case.tool, &case.args, &case.expected, case.baseline_limit);
    let mut single_args = args.clone();
    single_args["limit"] = json!(baseline_limit);
    let baseline = invoke(context, tool, single_args, scripted).await;
    let baseline_page = data(&baseline, scripted);
    assert_eq!(baseline_page["items"].as_array().unwrap().len(), 1);
    assert!(baseline_page["next_cursor"].is_string());
    let budget = size(&baseline);
    // RFC3339 timestamps have variable fractional precision. Later records can
    // need more bytes than the first, so traversal needs its own singleton budget.
    let traversal_budget = singleton_page_budget(context, tool, args, scripted).await;
    assert!(traversal_budget > budget);
    let mut ordinary_args = args.clone();
    ordinary_args["limit"] = json!(100);
    let ordinary = invoke(context, tool, ordinary_args.clone(), scripted).await;
    assert!(size(&ordinary) > budget);
    for mode in ["auto", "head_tail", "outline"] {
        let mut bounded = ordinary_args.clone();
        bounded["max_output_bytes"] = json!(budget);
        bounded["on_overflow"] = json!(mode);
        // Originally terminal page now has continuation and matches
        // the ordinary one-record page byte for byte.
        let first = invoke(context, tool, bounded.clone(), scripted).await;
        assert_eq!(first, baseline, "{tool} {mode}");
        bounded["max_output_bytes"] = json!(traversal_budget);
        let records = collect_bounded(context, tool, bounded, scripted).await;
        let seen: Vec<_> = records
            .iter()
            .map(|item| item["id"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(&seen, expected, "{tool} {mode}");
        assert_eq!(
            records,
            data(&ordinary, scripted)["items"]
                .as_array()
                .unwrap()
                .clone(),
            "retained records must be complete"
        );
        let mut too_small = ordinary_args.clone();
        too_small["on_overflow"] = json!(mode);
        too_small["max_output_bytes"] = json!(budget - 1);
        let result = invoke(context, tool, too_small, scripted).await;
        assert_error(&result, "No advancing whole-record page fits");
    }
    let mut strict = ordinary_args.clone();
    strict["on_overflow"] = json!("error");
    strict["max_output_bytes"] = json!(budget);
    assert_error(
        &invoke(context, tool, strict.clone(), scripted).await,
        "Output overflow",
    );
    strict["max_output_bytes"] = json!(size(&ordinary));
    assert_eq!(
        invoke(context, tool, strict.clone(), scripted).await,
        ordinary
    );
    strict["max_output_bytes"] = json!(size(&ordinary) - 1);
    assert_error(
        &invoke(context, tool, strict, scripted).await,
        "Output overflow",
    );
}

async fn singleton_page_budget(
    context: &TestContext,
    tool: &str,
    args: &Value,
    scripted: bool,
) -> usize {
    let mut args = args.clone();
    args["limit"] = json!(1);
    let mut budget = 0;
    for _ in 0..20 {
        let result = invoke(context, tool, args.clone(), scripted).await;
        let page = data(&result, scripted);
        assert!(page["items"].as_array().unwrap().len() <= 1);
        budget = budget.max(size(&result));
        if page["next_cursor"].is_null() {
            return budget;
        }
        args["cursor"] = page["next_cursor"].clone();
    }
    panic!("singleton list failed to terminate");
}

async fn collect_bounded(
    context: &TestContext,
    tool: &str,
    mut args: Value,
    scripted: bool,
) -> Vec<Value> {
    let budget = args["max_output_bytes"].as_u64().unwrap() as usize;
    let mut records = Vec::new();
    for _ in 0..20 {
        let result = invoke(context, tool, args.clone(), scripted).await;
        assert!(size(&result) <= budget);
        let page = data(&result, scripted);
        records.extend(page["items"].as_array().unwrap().iter().cloned());
        if page["next_cursor"].is_null() {
            return records;
        }
        assert!(!page["items"].as_array().unwrap().is_empty());
        args["cursor"] = page["next_cursor"].clone();
    }
    panic!("bounded list failed to terminate");
}

async fn seed_prefix_fixture(
    context: &TestContext,
) -> (String, Vec<String>, Vec<String>, Vec<String>) {
    let plan = create_plan(context, "List bytes").await;
    // The first and third task keys don't produce records. Record index and
    // storage-key index deliberately differ before each withheld record.
    let mut task_ids = Vec::new();
    let mut note_ids = Vec::new();
    let mut plan_ids = Vec::new();
    for (id, selected) in [
        ("a", false),
        ("b", true),
        ("c", false),
        ("d", true),
        ("e", true),
    ] {
        // Force a later singleton to exceed the first page's exact budget,
        // even when all generated timestamps happen to have equal precision.
        let summary = "\"\\\t\n文🙂".repeat(if id == "d" { 31 } else { 30 });
        let task = cid_from(&context.invoke("add_task", json!({"plan": plan, "id": id, "title": "Task", "status": if selected {"open"} else {"closed"}, "tags": if selected {vec!["keep"]} else {vec!["other"]}, "summary": summary, "body": "first\nsecond"}), None).await);
        if selected {
            task_ids.push(task);
        }
        note_ids.push(cid_from(
            &context
                .invoke(
                    "add_note",
                    // Listings cap a note's summary, so its author carries the bytes.
                    json!({"plan": plan, "id": id, "author": summary, "body": "first\r\nsecond"}),
                    None,
                )
                .await,
        ));
        plan_ids.push(cid_from(
            &context
                .invoke(
                    "add_plan",
                    json!({"name": id, "summary": summary}),
                    Some(context.caller.clone()),
                )
                .await,
        ));
    }
    // Include the container in its actual key order too.
    plan_ids.push(plan.clone());
    plan_ids.sort();

    (plan, task_ids, note_ids, plan_ids)
}

async fn seed_large_summaries(context: &TestContext, plan: &str) {
    let summary = "\"\\文🙂".repeat(6_000);
    for id in ["a", "b", "c"] {
        for tool in ["add_plan", "add_task", "add_note"] {
            let mut args = json!({"summary": summary});
            if tool == "add_plan" {
                args["name"] = json!(id);
            } else {
                args["plan"] = json!(plan);
                args["id"] = json!(id);
            }
            if tool == "add_task" {
                args["title"] = json!(id);
            }
            if tool == "add_note" {
                args["body"] = json!("body");
                // Listings cap a note's summary, so its author carries the bytes.
                args["author"] = json!(summary);
            }
            let result = context
                .invoke(tool, args, Some(context.caller.clone()))
                .await;
            assert_eq!(result["isError"], false);
        }
    }
}
