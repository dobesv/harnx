//! Operation display templates render the way the README documents them:
//! the call template sees the grouped tool input (`args.query.query`), and
//! the result template sees the success envelope or the error shape.

use harnx_core::tool::{render_tool_call_template, render_tool_result_template};
use harnx_openapi_tools::Catalog;
use serde_json::json;

use crate::common;

fn search_meta() -> serde_json::Map<String, serde_json::Value> {
    let catalog = Catalog::build(&common::load_fixture("display-templates.json"), "slack")
        .expect("fixture catalog");
    assert!(catalog.template_diagnostics.is_empty());
    catalog
        .tool_specs()
        .into_iter()
        .find(|spec| spec.name == "searchMessages")
        .and_then(|spec| spec.meta)
        .expect("searchMessages declares templates")
}

#[test]
fn call_template_renders_grouped_query_arguments() {
    let meta = search_meta();
    let template = meta["call_template"].as_str().expect("string template");
    let rendered = render_tool_call_template(template, &json!({"query": {"query": "deploy"}}), "")
        .expect("call template renders");
    assert_eq!(rendered, "Searched Slack for \"deploy\"");
}

#[test]
fn result_template_renders_success_and_error_shapes() {
    let meta = search_meta();
    let template = meta["result_template"].as_str().expect("string template");
    let success = json!({
        "status": 200,
        "headers": {"content-type": "application/json"},
        "body_encoding": "json",
        "body": {"ok": true, "messages": {"total": 3}}
    });
    assert_eq!(
        render_tool_result_template(template, &success, "").expect("success renders"),
        "3 matches (HTTP 200)"
    );
    let error = json!({
        "is_error": true,
        "error": "{\"error\":{\"kind\":\"http_error\",\"message\":\"upstream returned HTTP 404\",\"status\":404}}"
    });
    assert_eq!(
        render_tool_result_template(template, &error, "").expect("error renders"),
        "Slack search failed"
    );
}
