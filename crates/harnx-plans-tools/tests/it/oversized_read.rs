//! Serialized-envelope boundaries, default budgets and duplicate-text regression.

use super::read_output::invoke_for_script;
use super::{assert_error, cid_from, json_result, text, TestContext};
use serde_json::{json, Value};

pub(super) async fn invoke(
    context: &TestContext,
    tool: &str,
    args: Value,
    scripted: bool,
) -> Value {
    if scripted {
        invoke_for_script(context, tool, args).await
    } else {
        context.invoke(tool, args, None).await
    }
}

pub(super) fn data(result: &Value, scripted: bool) -> Value {
    assert_eq!(result["isError"], false, "{result}");
    if scripted {
        result["structuredContent"].clone()
    } else {
        json_result(result)
    }
}

pub(super) fn size(result: &Value) -> usize {
    serde_json::to_vec(result).unwrap().len()
}

pub(super) async fn seed(context: &TestContext, body: &str) -> (String, String, String) {
    let plan = cid_from(
        &context
            .invoke(
                "add_plan",
                json!({"name": "Bounded", "content": body}),
                Some(context.caller.clone()),
            )
            .await,
    );
    let task = cid_from(
        &context
            .invoke(
                "add_task",
                json!({"plan": plan, "id": "item", "title": "Task", "body": body}),
                None,
            )
            .await,
    );
    let note = cid_from(
        &context
            .invoke(
                "add_note",
                json!({"plan": plan, "id": "item", "body": body}),
                None,
            )
            .await,
    );
    (plan, task, note)
}

#[tokio::test]
async fn nats_getter_defaults_modes_overrides_and_tiny_budgets() {
    harnx_core::require_nextest();
    // This checks what the outline holds, not how fast it is built, and a
    // loaded machine can need more than the default budget.
    harnx_structure::set_parse_budget_for_tests(std::time::Duration::from_secs(120));
    let context = TestContext::start()
        .await
        .expect("installed pinned nats-server required");
    let body = (0..400)
        .map(|n| format!("## Section {n:03}\n\n{}\n\n", "text \"文🙂\\\t".repeat(80)))
        .collect::<String>();
    let (plan, task, note) = seed(&context, &body).await;
    for (tool, args, default, url) in [
        ("get_plan", json!({"plan": plan}), 131_072, &plan),
        ("get_task", json!({"plan": plan, "id": task}), 16_384, &task),
        (
            "get_note",
            json!({"plan": plan, "note_id": "item"}),
            16_384,
            &note,
        ),
    ] {
        for scripted in [false, true] {
            let case = GetterCase {
                tool,
                args: &args,
                default,
                url,
            };
            assert_preview_modes(&context, &case, scripted).await;
            let mut full_args = args.clone();
            full_args["on_overflow"] = json!("error");
            assert_error(
                &invoke(&context, tool, full_args.clone(), scripted).await,
                &format!("max_output_bytes={default}"),
            );
            full_args["max_output_bytes"] = json!(1_000_000);
            let complete = invoke(&context, tool, full_args.clone(), scripted).await;
            assert_eq!(data(&complete, scripted)["body"], body);
            let exact = size(&complete);
            full_args["max_output_bytes"] = json!(exact);
            assert_eq!(
                invoke(&context, tool, full_args.clone(), scripted).await,
                complete
            );
            full_args["max_output_bytes"] = json!(exact - 1);
            assert_error(
                &invoke(&context, tool, full_args, scripted).await,
                "Output overflow",
            );
            for mode in ["auto", "head_tail", "outline", "error"] {
                let mut tiny = args.clone();
                tiny["on_overflow"] = json!(mode);
                tiny["max_output_bytes"] = json!(1);
                let result = invoke(&context, tool, tiny, scripted).await;
                assert_error(&result, "Output overflow");
                assert!(
                    size(&result) < 2_000,
                    "tiny-budget error must remain concise"
                );
            }
        }
    }
}

#[tokio::test]
async fn nats_structured_131072_fixture_fits_once_not_twice_with_exact_body_round_trip() {
    let context = TestContext::start()
        .await
        .expect("installed pinned nats-server required");
    let body = json!({"record": "quoted \"text\" \\ 文🙂\n".repeat(3_600)}).to_string();
    let (plan, task, note) = seed(&context, &body).await;
    for (tool, args) in [
        ("get_plan", json!({"plan": plan})),
        ("get_task", json!({"plan": plan, "id": task})),
        ("get_note", json!({"plan": plan, "note_id": note})),
    ] {
        let mut args = args;
        args["max_output_bytes"] = json!(131_072);
        args["on_overflow"] = json!("error");
        let result = invoke(&context, tool, args, true).await;
        let document = data(&result, true);
        assert!(size(&result) <= 131_072, "{tool}: {}", size(&result));
        assert_eq!(document["body"].as_str(), Some(body.as_str()));
        assert_eq!(result["content"], json!([]));
        let mut old_duplicate = result;
        old_duplicate["content"] = json!([{"type": "text", "text": document.to_string()}]);
        assert!(
            size(&old_duplicate) > 131_072,
            "fixture must fail solely because of duplication"
        );
    }
}

#[tokio::test]
async fn nats_getter_default_budgets_accept_exact_envelopes_and_reject_one_byte_more() {
    let context = TestContext::start()
        .await
        .expect("installed pinned nats-server required");
    let (plan, task, note) = seed(&context, "placeholder").await;
    let store = context
        .jetstream
        .get_key_value(harnx_blob_store::plans::PLAN_BUCKET)
        .await
        .unwrap();
    for (tool, args, url, budget) in [
        ("get_plan", json!({"plan": plan}), &plan, 131_072),
        ("get_task", json!({"plan": plan, "id": task}), &task, 16_384),
        (
            "get_note",
            json!({"plan": plan, "note_id": note}),
            &note,
            16_384,
        ),
    ] {
        let url = harnx_core::cid_url::CidUrl::parse(url).unwrap();
        let stored = harnx_blob_store::plans::get_document(&store, &url)
            .await
            .unwrap()
            .unwrap();
        let end = stored.content.find("\n---\n").unwrap() + 5;
        let front = &stored.content[..end];
        for scripted in [false, true] {
            store
                .put(url.kv_key(), front.to_owned().into())
                .await
                .unwrap();
            let mut strict = args.clone();
            strict["on_overflow"] = json!("error");
            let empty = invoke(&context, tool, strict.clone(), scripted).await;
            let body = "x".repeat(budget - size(&empty));
            store
                .put(url.kv_key(), format!("{front}{body}").into())
                .await
                .unwrap();
            let exact = invoke(&context, tool, strict.clone(), scripted).await;
            assert_eq!(size(&exact), budget, "{tool}");
            assert_eq!(data(&exact, scripted)["body"], body);
            strict["max_output_bytes"] = json!(budget);
            assert_eq!(
                invoke(&context, tool, strict.clone(), scripted).await,
                exact
            );
            strict.as_object_mut().unwrap().remove("max_output_bytes");
            store
                .put(url.kv_key(), format!("{front}{body}x").into())
                .await
                .unwrap();
            assert_error(
                &invoke(&context, tool, strict, scripted).await,
                &format!("needs {} serialized envelope bytes", budget + 1),
            );
        }
    }
}

#[tokio::test]
async fn nats_explicit_outline_unavailable_returns_notice_and_fitting_head_tail_preview() {
    let context = TestContext::start()
        .await
        .expect("installed pinned nats-server required");
    let body = format!(
        "fallback-head\n{}omitted-middle-sentinel\n{}fallback-tail\n",
        "ordinary prose without structural headings\n".repeat(200),
        "more ordinary prose without structural headings\n".repeat(200),
    );
    assert!(
        harnx_structure::overflow::OverflowOutline::prepare(&body, None)
            .await
            .is_none(),
        "fixture must not offer a useful outline"
    );
    let (plan, task, note) = seed(&context, &body).await;
    let budget = 4096;
    for (tool, args) in [
        ("get_plan", json!({"plan": plan})),
        ("get_task", json!({"plan": plan, "id": task})),
        ("get_note", json!({"plan": plan, "note_id": note})),
    ] {
        let mut args = args;
        args["max_output_bytes"] = json!(budget);
        for mode in ["auto", "head_tail", "outline"] {
            args["on_overflow"] = json!(mode);
            let result = invoke(&context, tool, args.clone(), false).await;
            assert_eq!(result["isError"], false, "{tool}/{mode}: {result}");
            assert!(size(&result) <= budget, "{tool}/{mode}: {}", size(&result));
            let preview = text(&result);
            assert!(preview.contains("not a complete document"), "{preview}");
            assert!(preview.contains("fallback-head"), "{preview}");
            assert!(preview.contains("fallback-tail"), "{preview}");
            assert!(preview.contains("[truncated:"), "{preview}");
            assert!(!preview.contains("omitted-middle-sentinel"), "{preview}");
            assert!(!preview.contains("Preview outline"), "{preview}");
            assert_eq!(
                preview.contains("Outline unavailable within budget; head/tail preview:"),
                mode == "outline",
                "{tool}/{mode}: {preview}"
            );
            assert!(preview.contains(tool), "{preview}");
            assert!(preview.contains("on_overflow"), "{preview}");
        }
        args["on_overflow"] = json!("error");
        assert_error(
            &invoke(&context, tool, args.clone(), false).await,
            "Output overflow",
        );
        args["max_output_bytes"] = json!(100_000);
        let complete = invoke(&context, tool, args, false).await;
        assert!(size(&complete) > budget);
        assert_eq!(data(&complete, false)["body"], body);
    }
}

struct GetterCase<'a> {
    tool: &'a str,
    args: &'a Value,
    default: usize,
    url: &'a str,
}

async fn assert_preview_modes(context: &TestContext, case: &GetterCase<'_>, scripted: bool) {
    let (tool, args, default, url) = (case.tool, case.args, case.default, case.url);
    for mode in [None, Some("auto"), Some("head_tail"), Some("outline")] {
        let mut args = args.clone();
        if let Some(mode) = mode {
            args["on_overflow"] = json!(mode);
        }
        let result = invoke(context, tool, args, scripted).await;
        assert!(
            size(&result) <= default,
            "{tool}: {} > {default}",
            size(&result)
        );
        assert_eq!(result["isError"], false, "{result}");
        if scripted {
            let preview = &result["structuredContent"];
            assert_eq!(preview["status"], "preview");
            assert_eq!(preview.as_object().unwrap().len(), 3);
            assert!(preview["preview"].is_string());
            assert!(preview["recovery"].as_str().unwrap().contains(tool));
            assert!(preview["recovery"]
                .as_str()
                .unwrap()
                .contains(&format!("attachment_read on {url}")));
            assert!(preview["recovery"]
                .as_str()
                .unwrap()
                .contains("\"on_overflow\":\"error\""));
            assert_eq!(result["content"], json!([]));
            // Every script non-error mode resolves to head/tail.
            assert!(!preview["preview"]
                .as_str()
                .unwrap()
                .contains("Preview outline"));
        } else {
            assert!(text(&result).contains("not a complete document"));
            assert!(text(&result).contains(tool));
            if mode != Some("head_tail") {
                assert!(text(&result).contains("Preview outline"));
            }
        }
    }
}
