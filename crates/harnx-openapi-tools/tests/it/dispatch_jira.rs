//! Loopback wire-recorder and all-630-operation request-construction tests for
//! the pinned official Jira Cloud platform REST v3 fixture.

use crate::{
    common,
    dispatch_recorder::{MockRecorder, PlannedResponse},
};

use std::collections::BTreeSet;
use std::sync::Arc;

use base64::{engine::general_purpose::STANDARD, Engine};
use harnx_core::json_schema::JsonSchema;
use harnx_openapi_tools::dispatch::{DispatchConfig, Dispatcher};
use harnx_openapi_tools::{Catalog, MediaKind, SpecPatchLimits};
use harnx_toolset::{ToolInvokeError, Toolset};
use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use serde_json::{json, Map, Value};
use tokio_util::sync::CancellationToken;

const FIXTURE: &str = "jira-swagger-v3.json";
const SERVER: &str = "jira";
const EXPECTED_OPERATIONS: usize = 630;
const PATH_DATA: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

async fn jira_recorder() -> MockRecorder {
    MockRecorder::spawn_http(Arc::new(|_| PlannedResponse::json("200 OK", vec![], "{}"))).await
}

fn target_path(target: &str) -> &str {
    target.split_once('?').map_or(target, |(path, _)| path)
}

fn target_query(target: &str) -> Option<&str> {
    target.split_once('?').map(|(_, query)| query)
}

#[derive(Debug)]
struct MultipartPart {
    disposition: String,
    content_type: Option<String>,
    body: Vec<u8>,
}

fn parse_multipart(content_type: &str, body: &[u8]) -> Vec<MultipartPart> {
    let boundary = content_type
        .split("boundary=")
        .nth(1)
        .expect("multipart boundary in Content-Type")
        .split(';')
        .next()
        .unwrap()
        .trim();
    let start_marker = format!("--{boundary}\r\n").into_bytes();
    let next_marker = format!("\r\n--{boundary}").into_bytes();
    assert!(
        body.starts_with(&start_marker),
        "multipart body must start with boundary"
    );
    let mut pos = start_marker.len();
    let mut parts = Vec::new();
    while pos < body.len() {
        let header_end = find_subslice(&body[pos..], b"\r\n\r\n")
            .expect("multipart part headers terminated by CRLFCRLF");
        let header_text = std::str::from_utf8(&body[pos..pos + header_end]).unwrap();
        let (disposition, part_type) = parse_part_headers(header_text);
        let data_start = pos + header_end + 4;
        let boundary_rel = find_subslice(&body[data_start..], &next_marker)
            .expect("multipart part terminated by boundary");
        let part_body = body[data_start..data_start + boundary_rel].to_vec();
        parts.push(MultipartPart {
            disposition,
            content_type: part_type,
            body: part_body,
        });
        let after_marker = data_start + boundary_rel + next_marker.len();
        if body[after_marker..].starts_with(b"--") {
            break;
        }
        assert!(
            body[after_marker..].starts_with(b"\r\n"),
            "boundary must end with CRLF"
        );
        pos = after_marker + 2;
    }
    parts
}

fn parse_part_headers(header_text: &str) -> (String, Option<String>) {
    let mut disposition = String::new();
    let mut content_type = None;
    for line in header_text.split("\r\n") {
        let (name, value) = line.split_once(':').expect("valid part header");
        if name.eq_ignore_ascii_case("content-disposition") {
            disposition = value.trim().to_string();
        } else if name.eq_ignore_ascii_case("content-type") {
            content_type = Some(value.trim().to_string());
        }
    }
    (disposition, content_type)
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn jira_catalog() -> Catalog {
    let document = common::load_fixture(FIXTURE);
    Catalog::build(&document, SERVER).expect("pinned Jira fixture must normalize")
}

fn witness_patches() -> Vec<String> {
    [
        r#".components.schemas.IssueBulkMovePayload.required[0] = "targetToSourcesMapping""#,
        r#".components.schemas.targetToSourcesMapping.required[4] = "issueIdsOrKeys""#,
        r#".components.schemas.SecuritySchemeMembersRequest.required[0] = "members""#,
    ]
    .into_iter()
    .map(str::to_string)
    .collect()
}

fn dispatcher_for_recorder(
    catalog: Catalog,
    recorder: &MockRecorder,
    prefix: &str,
    allow_headers: Vec<String>,
) -> Dispatcher {
    let mut config = DispatchConfig {
        base_url: Some(recorder.url(prefix)),
        allow_headers,
        ..Default::default()
    };
    config.allow_destination("127.0.0.1", Some(recorder.port));
    Dispatcher::new(catalog, config).expect("dispatcher must initialize for loopback")
}

fn expected_path(prefix: &str, template: &str, path_group: Option<&Map<String, Value>>) -> String {
    let prefix = prefix.trim_end_matches('/');
    let mut out = prefix.to_owned();
    let mut rest = template;
    while let Some((literal, placeholder)) = rest.split_once('{') {
        out.push_str(literal);
        let (name, tail) = placeholder.split_once('}').unwrap();
        let value = path_group.and_then(|group| group.get(name)).unwrap();
        let text = match value {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            Value::Bool(b) => b.to_string(),
            _ => String::new(),
        };
        out.push_str(&utf8_percent_encode(&text, PATH_DATA).to_string());
        rest = tail;
    }
    out.push_str(rest);
    out
}

async fn assert_wildcard_avatar_wire(
    tool_name: &str,
    expected_target: &str,
    content_type: &str,
    raw_bytes: &[u8],
    args: Value,
) {
    let recorder = jira_recorder().await;
    let dispatcher = dispatcher_for_recorder(jira_catalog(), &recorder, "", Vec::new());
    let result = dispatcher
        .invoke(tool_name, args, CancellationToken::new())
        .await
        .unwrap_or_else(|error| panic!("{tool_name} invoke failed: {error}"));
    assert_eq!(result["status"], json!(200));

    let requests = recorder.requests();
    assert_eq!(requests.len(), 1);
    let req = &requests[0];
    assert_eq!(req.method, "POST");
    assert_eq!(req.target, expected_target);
    assert_eq!(req.header("content-type"), Some(content_type));
    assert_eq!(req.body, raw_bytes);
}

async fn assert_plans_json_patch_wire(
    tool_name: &str,
    expected_wire_path: &str,
    expected_query: Option<&str>,
    args: Value,
    expected_patch: Value,
) {
    let recorder = jira_recorder().await;
    let dispatcher = dispatcher_for_recorder(jira_catalog(), &recorder, "", Vec::new());
    let result = dispatcher
        .invoke(tool_name, args, CancellationToken::new())
        .await
        .unwrap_or_else(|error| panic!("{tool_name} invoke failed: {error}"));
    assert_eq!(result["status"], json!(200));

    let requests = recorder.requests();
    assert_eq!(requests.len(), 1);
    let req = &requests[0];
    assert_eq!(req.method, "PUT");
    assert_eq!(target_path(&req.target), expected_wire_path);
    assert_eq!(target_query(&req.target), expected_query);
    assert_eq!(
        req.header("content-type"),
        Some("application/json-patch+json")
    );
    let wire_json: Value =
        serde_json::from_slice(&req.body).expect("JSON Patch wire body must be valid JSON");
    assert!(
        wire_json.is_array(),
        "JSON Patch wire body must be an array"
    );
    assert_eq!(wire_json, expected_patch);
}

#[tokio::test]
async fn wire_wildcard_avatar_create_issue_type_avatar() {
    harnx_core::require_nextest();
    let png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR-issue-type";
    assert_wildcard_avatar_wire(
        "createIssueTypeAvatar",
        "/rest/api/3/issuetype/10001/avatar2?x=2&y=4&size=48",
        "image/png",
        png,
        json!({
            "path": {"id": "10001"},
            "query": {"x": 2, "y": 4, "size": 48},
            "body": {
                "content_type": "image/png",
                "encoding": "base64",
                "base64": STANDARD.encode(png)
            }
        }),
    )
    .await;
}

#[tokio::test]
async fn wire_wildcard_avatar_create_project_avatar() {
    harnx_core::require_nextest();
    let jpeg = b"\xff\xd8\xff\xe0\x00\x10JFIF-project";
    assert_wildcard_avatar_wire(
        "createProjectAvatar",
        "/rest/api/3/project/EX/avatar2?x=1&y=2&size=64",
        "image/jpeg",
        jpeg,
        json!({
            "path": {"projectIdOrKey": "EX"},
            "query": {"x": 1, "y": 2, "size": 64},
            "body": {
                "content_type": "image/jpeg",
                "encoding": "base64",
                "base64": STANDARD.encode(jpeg)
            }
        }),
    )
    .await;
}

#[tokio::test]
async fn wire_wildcard_avatar_store_avatar() {
    harnx_core::require_nextest();
    let webp = b"RIFF\x00\x00\x00\x00WEBP-universal";
    assert_wildcard_avatar_wire(
        "storeAvatar",
        "/rest/api/3/universal_avatar/type/project/owner/42?size=32",
        "image/webp",
        webp,
        json!({
            "path": {"type": "project", "entityId": "42"},
            "query": {"size": 32},
            "body": {
                "content_type": "image/webp",
                "encoding": "base64",
                "base64": STANDARD.encode(webp)
            }
        }),
    )
    .await;
}

#[tokio::test]
async fn wire_plans_json_patch_update_plan() {
    harnx_core::require_nextest();
    let patch = json!([{"op": "replace", "path": "/scheduling/estimation", "value": "Days"}]);
    assert_plans_json_patch_wire(
        "updatePlan",
        "/rest/api/3/plans/plan/101",
        Some("useGroupId=true"),
        json!({
            "path": {"planId": 101},
            "query": {"useGroupId": true},
            "body": patch.clone()
        }),
        patch,
    )
    .await;
}

#[tokio::test]
async fn wire_plans_json_patch_update_atlassian_team() {
    harnx_core::require_nextest();
    let patch = json!([{"op": "replace", "path": "/planningStyle", "value": "Kanban"}]);
    assert_plans_json_patch_wire(
        "updateAtlassianTeam",
        "/rest/api/3/plans/plan/101/team/atlassian/team-9",
        None,
        json!({
            "path": {"planId": 101, "atlassianTeamId": "team-9"},
            "body": patch.clone()
        }),
        patch,
    )
    .await;
}

#[tokio::test]
async fn wire_plans_json_patch_update_plan_only_team() {
    harnx_core::require_nextest();
    let patch = json!([{"op": "add", "path": "/capacity", "value": 40}]);
    assert_plans_json_patch_wire(
        "updatePlanOnlyTeam",
        "/rest/api/3/plans/plan/101/team/planonly/77",
        None,
        json!({
            "path": {"planId": 101, "planOnlyTeamId": 77},
            "body": patch.clone()
        }),
        patch,
    )
    .await;
}

#[tokio::test]
async fn wire_set_issue_navigator_default_columns_form_repeated_columns() {
    harnx_core::require_nextest();
    let recorder = jira_recorder().await;
    let dispatcher = dispatcher_for_recorder(jira_catalog(), &recorder, "", Vec::new());
    let args = json!({
        "body": {
            "content_type": "application/x-www-form-urlencoded",
            "encoding": "form",
            "fields": [
                {"name": "columns", "value": "summary"},
                {"name": "columns", "value": "status"},
                {"name": "columns", "value": "priority"}
            ]
        }
    });
    let result = dispatcher
        .invoke(
            "setIssueNavigatorDefaultColumns",
            args,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(result["status"], json!(200));

    let requests = recorder.requests();
    assert_eq!(requests.len(), 1);
    let req = &requests[0];
    assert_eq!(req.method, "PUT");
    assert_eq!(target_path(&req.target), "/rest/api/3/settings/columns");
    assert_eq!(
        req.header("content-type"),
        Some("application/x-www-form-urlencoded")
    );
    assert_eq!(
        std::str::from_utf8(&req.body).unwrap(),
        "columns=summary&columns=status&columns=priority"
    );
}

#[tokio::test]
async fn wire_set_user_columns_form_repeated_columns() {
    harnx_core::require_nextest();
    let recorder = jira_recorder().await;
    let dispatcher = dispatcher_for_recorder(jira_catalog(), &recorder, "", Vec::new());
    let args = json!({
        "query": {"accountId": "5b10ac8d82e05b22cc7d4ef5"},
        "body": {
            "content_type": "application/x-www-form-urlencoded",
            "encoding": "form",
            "fields": [
                {"name": "columns", "value": "issuetype"},
                {"name": "columns", "value": "assignee"}
            ]
        }
    });
    let result = dispatcher
        .invoke("setUserColumns", args, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(result["status"], json!(200));

    let requests = recorder.requests();
    assert_eq!(requests.len(), 1);
    let req = &requests[0];
    assert_eq!(req.method, "PUT");
    assert_eq!(target_path(&req.target), "/rest/api/3/user/columns");
    assert_eq!(
        target_query(&req.target),
        Some("accountId=5b10ac8d82e05b22cc7d4ef5")
    );
    assert_eq!(
        req.header("content-type"),
        Some("application/x-www-form-urlencoded")
    );
    assert_eq!(
        std::str::from_utf8(&req.body).unwrap(),
        "columns=issuetype&columns=assignee"
    );
}

#[tokio::test]
async fn wire_add_attachment_repeated_file_and_atlassian_token() {
    harnx_core::require_nextest();
    let recorder = jira_recorder().await;
    let first_bytes = b"attachment one\r\nline two";
    let second_bytes = b"\x00\xff\x10\x20binary-attachment";
    let args = json!({
        "path": {"issueIdOrKey": "PROJ-7"},
        "headers": {"X-Atlassian-Token": "no-check"},
        "body": {
            "content_type": "multipart/form-data",
            "encoding": "multipart",
            "parts": [
                {
                    "name": "file",
                    "base64": STANDARD.encode(first_bytes),
                    "filename": "a.txt",
                    "content_type": "text/plain"
                },
                {
                    "name": "file",
                    "base64": STANDARD.encode(second_bytes),
                    "filename": "b.bin",
                    "content_type": "application/octet-stream"
                }
            ]
        }
    });

    // Without allow_headers, X-Atlassian-Token is rejected before network I/O.
    let unallowed = dispatcher_for_recorder(jira_catalog(), &recorder, "", Vec::new());
    let err = unallowed
        .prepare_request("addAttachment", &args)
        .unwrap_err();
    assert!(matches!(err, ToolInvokeError::Recoverable(_)), "{err:?}");

    let dispatcher = dispatcher_for_recorder(
        jira_catalog(),
        &recorder,
        "/ex/jira/cloud-1",
        vec!["X-Atlassian-Token".to_string()],
    );
    let result = dispatcher
        .invoke("addAttachment", args, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(result["status"], json!(200));

    let requests = recorder.requests();
    assert_eq!(requests.len(), 1);
    let req = &requests[0];
    assert_eq!(req.method, "POST");
    assert_eq!(
        target_path(&req.target),
        "/ex/jira/cloud-1/rest/api/3/issue/PROJ-7/attachments"
    );
    assert_eq!(req.header("x-atlassian-token"), Some("no-check"));
    let content_type = req
        .header("content-type")
        .expect("multipart Content-Type header");
    assert!(
        content_type.starts_with("multipart/form-data; boundary="),
        "{content_type}"
    );
    let parts = parse_multipart(content_type, &req.body);
    assert_eq!(parts.len(), 2);
    assert_eq!(
        parts[0].disposition,
        r#"form-data; name="file"; filename="a.txt""#
    );
    assert_eq!(parts[0].content_type.as_deref(), Some("text/plain"));
    assert_eq!(parts[0].body, first_bytes);
    assert_eq!(
        parts[1].disposition,
        r#"form-data; name="file"; filename="b.bin""#
    );
    assert_eq!(
        parts[1].content_type.as_deref(),
        Some("application/octet-stream")
    );
    assert_eq!(parts[1].body, second_bytes);
}

#[test]
fn pinned_wildcard_avatar_and_plans_patch_inventories_match_recorded_tests() {
    harnx_core::require_nextest();
    let catalog = jira_catalog();
    let wildcard_avatars: BTreeSet<&str> = catalog
        .operations
        .iter()
        .filter(|op| {
            op.raw_tool_name.to_ascii_lowercase().contains("avatar")
                && op
                    .body
                    .as_ref()
                    .is_some_and(|b| b.branches.iter().any(|br| br.kind == MediaKind::Wildcard))
        })
        .map(|op| op.raw_tool_name.as_str())
        .collect();
    assert_eq!(
        wildcard_avatars,
        BTreeSet::from([
            "createIssueTypeAvatar",
            "createProjectAvatar",
            "storeAvatar"
        ])
    );

    let json_patch_ops: BTreeSet<&str> = catalog
        .operations
        .iter()
        .filter(|op| {
            op.body
                .as_ref()
                .is_some_and(|b| b.branches.iter().any(|br| br.kind == MediaKind::JsonPatch))
        })
        .map(|op| op.raw_tool_name.as_str())
        .collect();
    assert_eq!(
        json_patch_ops,
        BTreeSet::from(["updateAtlassianTeam", "updatePlan", "updatePlanOnlyTeam"])
    );
}

fn verify_synthesized_request(
    dispatcher: &Dispatcher,
    catalog: &Catalog,
    prefix: &str,
    spec_name: &str,
    input_schema: &Value,
) -> Result<(), String> {
    let operation = catalog
        .find_operation(spec_name)
        .unwrap_or_else(|| panic!("missing catalog operation for {spec_name}"));
    let defs = input_schema
        .get("$defs")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let args = common::synthesize(input_schema, &defs);
    let raw_validator = jsonschema::validator_for(input_schema)
        .unwrap_or_else(|e| panic!("{}: raw schema invalid: {e}", operation.context()));
    let core_schema = JsonSchema::from_tool_schema(input_schema.clone())
        .unwrap_or_else(|e| panic!("{}: core conversion failed: {e}", operation.context()));
    let core_validator = jsonschema::validator_for(core_schema.as_value())
        .unwrap_or_else(|e| panic!("{}: core schema invalid: {e}", operation.context()));

    if raw_validator.validate(&args).is_err() || core_validator.validate(&args).is_err() {
        assert!(
            matches!(
                dispatcher.prepare_request(spec_name, &args),
                Err(ToolInvokeError::Recoverable(_))
            ),
            "{}: invalid synthesized args must be rejected by prepare_request",
            operation.context()
        );
        return Err(operation.context());
    }

    let request = dispatcher
        .prepare_request(spec_name, &args)
        .unwrap_or_else(|e| panic!("{}: prepare_request failed: {e}", operation.context()));
    assert_eq!(
        request.method().as_str().to_ascii_lowercase(),
        operation.method,
        "method mismatch for {}",
        operation.context()
    );
    let expected = expected_path(prefix, &operation.path, args["path"].as_object());
    assert_eq!(
        request.url().path(),
        expected,
        "path mismatch for {}",
        operation.context()
    );
    if operation.body.as_ref().is_some_and(|body| body.required) {
        let bytes = request
            .body()
            .and_then(|body| body.as_bytes())
            .unwrap_or_else(|| panic!("{}: required body must be buffered", operation.context()));
        assert!(
            !bytes.is_empty(),
            "{}: required body must not be empty",
            operation.context()
        );
    }
    Ok(())
}

#[test]
fn patched_jira_all_630_operations_validate_raw_core_and_build_requests() {
    harnx_core::require_nextest();
    let document = common::load_fixture(FIXTURE);
    let catalog = Catalog::build_patched(
        &document,
        SERVER,
        &witness_patches(),
        SpecPatchLimits::default(),
    )
    .expect("patched Jira fixture must normalize");
    assert_eq!(catalog.operations.len(), EXPECTED_OPERATIONS);
    assert!(
        catalog.schema_diagnostics.is_empty(),
        "witness patches must resolve all contradictions: {:?}",
        catalog.schema_diagnostics
    );

    const PREFIX: &str = "/ex/jira/cloud-1";
    let mut config = DispatchConfig {
        base_url: Some(format!("http://127.0.0.1:8080{PREFIX}")),
        ..Default::default()
    };
    config.allow_destination("127.0.0.1", Some(8080));
    let dispatcher = Dispatcher::new(catalog.clone(), config)
        .expect("patched Jira catalog must build a dispatcher");

    let specs = dispatcher.tools();
    assert_eq!(specs.len(), EXPECTED_OPERATIONS);
    let mut constructed = 0usize;
    for spec in &specs {
        verify_synthesized_request(
            &dispatcher,
            &catalog,
            PREFIX,
            &spec.name,
            &spec.input_schema,
        )
        .unwrap_or_else(|ctx| panic!("patched operation {ctx} was not constructible"));
        constructed += 1;
    }
    assert_eq!(constructed, EXPECTED_OPERATIONS);
}

#[test]
fn default_jira_630_preserves_all_operations_and_two_diagnosed_contradictions() {
    harnx_core::require_nextest();
    let catalog = jira_catalog();
    assert_eq!(catalog.operations.len(), EXPECTED_OPERATIONS);
    assert_eq!(
        catalog.schema_diagnostics.len(),
        3,
        "default mode must keep all 3 contradiction diagnostics: {:?}",
        catalog.schema_diagnostics
    );
    for needle in [
        "targetToMultipleSourceMapping",
        "issueIdOrKeys",
        "securitySchemeLevelMembers",
    ] {
        assert!(
            catalog
                .schema_diagnostics
                .iter()
                .any(|message| message.contains(needle)),
            "missing diagnostic for {needle}"
        );
    }

    const PREFIX: &str = "/ex/jira/default";
    let mut config = DispatchConfig {
        base_url: Some(format!("http://127.0.0.1:8080{PREFIX}")),
        ..Default::default()
    };
    config.allow_destination("127.0.0.1", Some(8080));
    let dispatcher = Dispatcher::new(catalog.clone(), config)
        .expect("default Jira catalog must still construct a dispatcher");

    let specs = dispatcher.tools();
    assert_eq!(specs.len(), EXPECTED_OPERATIONS);
    let mut rejected = Vec::new();
    let mut constructed = 0usize;
    for spec in &specs {
        match verify_synthesized_request(
            &dispatcher,
            &catalog,
            PREFIX,
            &spec.name,
            &spec.input_schema,
        ) {
            Ok(()) => constructed += 1,
            Err(ctx) => rejected.push(ctx),
        }
    }
    rejected.sort();
    assert_eq!(
        rejected,
        vec![
            "POST /rest/api/3/bulk/issues/move".to_string(),
            "PUT /rest/api/3/issuesecurityschemes/{schemeId}/level/{levelId}/member".to_string(),
        ]
    );
    assert_eq!(constructed, EXPECTED_OPERATIONS - 2);
}
