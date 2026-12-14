use super::oversized_read::{data, invoke, seed, size};
use super::{assert_error, cid_from, create_plan, TestContext};
use serde_json::{json, Value};

#[tokio::test]
async fn nats_getter_body_line_selection_is_literal_including_zero_overlap_crlf() {
    let context = TestContext::start()
        .await
        .expect("installed pinned nats-server required");
    let body = "  first\t\r\n\nthird 文🙂\r\nlast\r";
    let (plan, task, note) = seed(&context, body).await;
    for (tool, args) in [
        ("get_plan", json!({"plan": plan})),
        ("get_task", json!({"plan": plan, "id": task})),
        ("get_note", json!({"plan": plan, "note_id": note})),
    ] {
        for scripted in [false, true] {
            assert_literal_windows(&context, tool, &args, scripted).await;
            let mut bad = args.clone();
            bad["head_lines"] = json!(0);
            bad["on_overflow"] = json!("outline");
            assert_error(
                &invoke(&context, tool, bad, scripted).await,
                "cannot combine",
            );
            // Selection, not the full stored document, defines completeness.
            let mut selected = args.clone();
            selected["head_lines"] = json!(0);
            selected["on_overflow"] = json!("error");
            let small = invoke(&context, tool, selected.clone(), scripted).await;
            selected["max_output_bytes"] = json!(size(&small));
            assert_eq!(
                invoke(&context, tool, selected.clone(), scripted).await,
                small
            );
            selected["max_output_bytes"] = json!(size(&small) - 1);
            assert_error(
                &invoke(&context, tool, selected, scripted).await,
                "Output overflow",
            );
        }
    }
}

#[tokio::test]
async fn nats_getter_preview_never_reloads_unselected_body_lines() {
    let context = TestContext::start()
        .await
        .expect("installed pinned nats-server required");
    let body = format!("{}\nHIDDEN_UNSELECTED\n", "SELECTED \"\\文🙂".repeat(3_000));
    let (plan, task, note) = seed(&context, &body).await;
    for (tool, args) in [
        ("get_plan", json!({"plan": plan})),
        ("get_task", json!({"plan": plan, "id": task})),
        ("get_note", json!({"plan": plan, "note_id": note})),
    ] {
        for scripted in [false, true] {
            for mode in ["auto", "head_tail"] {
                let mut args = args.clone();
                args["head_lines"] = json!(1);
                args["on_overflow"] = json!(mode);
                args["max_output_bytes"] = json!(2_000);
                let result = invoke(&context, tool, args, scripted).await;
                assert_eq!(result["isError"], false, "{result}");
                assert!(size(&result) <= 2_000);
                assert!(!result.to_string().contains("HIDDEN_UNSELECTED"));
                if scripted {
                    assert_eq!(result["structuredContent"]["status"], "preview");
                }
            }
        }
    }
}

#[tokio::test]
async fn nats_note_and_task_lists_use_identical_literal_first_line_previews() {
    let context = TestContext::start()
        .await
        .expect("installed pinned nats-server required");
    let plan = create_plan(&context, "Previews").await;
    let cases = [
        ("".to_owned(), "".to_owned()),
        ("\nsecond".into(), "".into()),
        ("\r\nsecond".into(), "".into()),
        ("  leading \t\nsecond".into(), "  leading \t".into()),
        ("  leading \t\r\nsecond".into(), "  leading \t".into()),
        ("lone\rcarriage".into(), "lone\rcarriage".into()),
        ("trailing\r".into(), "trailing\r".into()),
        ("é🙂".repeat(100), "é🙂".repeat(100)),
        (format!("{}x", "é🙂".repeat(100)), "é🙂".repeat(100)),
        ("x".repeat(199), "x".repeat(199)),
        ("x".repeat(201), "x".repeat(200)),
    ];
    let mut expected = Vec::new();
    for (index, (body, preview)) in cases.into_iter().enumerate() {
        let id = format!("item-{index:02}");
        for kind in ["note", "task"] {
            let mut args = json!({"plan": plan, "id": id, "body": body});
            if kind == "task" {
                args["title"] = json!("Task");
            }
            let url = cid_from(&context.invoke(&format!("add_{kind}"), args, None).await);
            let args = if kind == "note" {
                json!({"plan": plan, "note_id": url})
            } else {
                json!({"plan": plan, "id": url})
            };
            assert_eq!(
                data(
                    &invoke(&context, &format!("get_{kind}"), args, true).await,
                    true
                )["body"],
                body
            );
        }
        expected.push(preview);
    }
    for scripted in [false, true] {
        for tool in ["list_notes", "list_tasks"] {
            let page = data(
                &invoke(&context, tool, json!({"plan": plan}), scripted).await,
                scripted,
            );
            let bodies: Vec<_> = page["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| item["body"].as_str().unwrap().to_owned())
                .collect();
            assert_eq!(bodies, expected, "{tool}");
        }
    }
}

#[tokio::test]
async fn nats_all_six_read_schemas_validate_controls_without_mutation_changes() {
    let context = TestContext::start()
        .await
        .expect("installed pinned nats-server required");
    let (plan, task, note) = seed(&context, "body").await;
    for (tool, args) in [
        ("get_plan", json!({"plan": plan})),
        ("get_task", json!({"plan": plan, "id": task})),
        ("get_note", json!({"plan": plan, "note_id": note})),
        ("list_plans", json!({})),
        ("list_tasks", json!({"plan": plan})),
        ("list_notes", json!({"plan": plan})),
    ] {
        for scripted in [false, true] {
            assert_control_validation(&context, tool, &args, scripted).await;
        }
    }
}

async fn assert_literal_windows(context: &TestContext, tool: &str, args: &Value, scripted: bool) {
    let full = data(
        &invoke(context, tool, args.clone(), scripted).await,
        scripted,
    );
    let body = full["body"].as_str().unwrap();
    for (head, tail, expected) in [
        (None, None, body),
        (Some(0), None, ""),
        (None, Some(0), ""),
        (Some(0), Some(0), ""),
        (Some(1), None, "  first\t\r\n"),
        (None, Some(1), "last\r"),
        (Some(1), Some(1), "  first\t\r\nlast\r"),
        (Some(3), Some(3), body),
        (Some(u64::MAX), Some(0), body),
    ] {
        for mode in [None, Some("auto"), Some("head_tail"), Some("error")] {
            let mut selected = args.clone();
            if let Some(head) = head {
                selected["head_lines"] = json!(head);
            }
            if let Some(tail) = tail {
                selected["tail_lines"] = json!(tail);
            }
            if let Some(mode) = mode {
                selected["on_overflow"] = json!(mode);
            }
            let result = invoke(context, tool, selected, scripted).await;
            let mut expected_document = full.clone();
            expected_document["body"] = json!(expected);
            assert_eq!(data(&result, scripted), expected_document, "{tool}");
        }
    }
}

async fn assert_control_validation(
    context: &TestContext,
    tool: &str,
    args: &Value,
    scripted: bool,
) {
    for (field, value) in [
        ("max_output_bytes", json!(0)),
        ("max_output_bytes", json!(-1)),
        ("head_lines", json!(-1)),
        ("tail_lines", json!(-1)),
        ("on_overflow", json!("unknown")),
        ("unknown", json!(1)),
    ] {
        let mut bad = args.clone();
        bad[field] = value;
        assert_eq!(
            invoke(context, tool, bad, scripted).await["isError"],
            true,
            "{tool}.{field}"
        );
    }
    for field in ["head_lines", "tail_lines"] {
        if tool.starts_with("list_") {
            let mut bad = args.clone();
            bad[field] = json!(0);
            assert_error(
                &invoke(context, tool, bad, scripted).await,
                "do not apply to lists",
            );
        }
    }
    let mut nulls = args.clone();
    for field in [
        "max_output_bytes",
        "head_lines",
        "tail_lines",
        "on_overflow",
    ] {
        nulls[field] = Value::Null;
    }
    assert_eq!(
        invoke(context, tool, nulls, scripted).await["isError"],
        false
    );
}
