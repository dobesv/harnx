use super::*;
use crate::compact::materialization::retained_value_cost;
use crate::error::SpecError;
use serde_json::json;

fn sibling_expansion_document(paths: &[&str]) -> SpecDocument {
    let mut path_items = Map::new();
    for path in paths {
        path_items.insert(
            (*path).to_string(),
            serde_json::json!({
                "post": {
                    "operationId": path.trim_start_matches('/'),
                    "requestBody": {
                        "required": true,
                        "content": {
                            "application/json": {
                                "schema": {
                                    "$ref": "#/components/schemas/Payload",
                                    "minLength": 1
                                }
                            }
                        }
                    },
                    "responses": {"200": {"description": "ok"}}
                }
            }),
        );
    }
    SpecDocument::from_value(serde_json::json!({
        "openapi": "3.0.1",
        "paths": path_items,
        "components": {"schemas": {"Payload": {"type": "string"}}}
    }))
    .unwrap()
}

/// Normalize a document under a shared budget, with the boilerplate every
/// budget test needs: schemes, a namer, and a diagnostics sink.
fn budgeted_normalize(
    document: &SpecDocument,
    value_limit: usize,
    byte_limit: usize,
) -> SpecResult<(Vec<NormalizedOperation>, MaterializationCost)> {
    let schemes = SecuritySchemes::collect(document).unwrap();
    let mut namer = Namer::new("budget").unwrap();
    let mut diagnostics = NormalizeDiagnostics::default();
    normalize_document_with_budget(
        document,
        &mut namer,
        &schemes,
        &mut diagnostics,
        MaterializationBudget::new(value_limit, byte_limit),
    )
}

#[test]
fn retained_sibling_expansion_uses_shared_document_budget_across_operations() {
    harnx_core::require_nextest();
    const VALUE_LIMIT: usize = 1_000;
    const BYTE_LIMIT: usize = 1_000;

    // Identical operations each fit within this budget on their own.
    for path in ["/first", "/second"] {
        let (operations, used) = budgeted_normalize(
            &sibling_expansion_document(&[path]),
            VALUE_LIMIT,
            BYTE_LIMIT,
        )
        .unwrap();
        assert_eq!(operations.len(), 1);
        assert!(used.values > 0, "{path} must charge sibling expansion");
        assert!(used.bytes > 0, "{path} must charge estimated bytes");
        assert!(used.values < VALUE_LIMIT);
        assert!(used.bytes < BYTE_LIMIT);
        assert!(used.bytes.saturating_mul(2) > BYTE_LIMIT);
    }

    let error = match budgeted_normalize(
        &sibling_expansion_document(&["/first", "/second"]),
        VALUE_LIMIT,
        BYTE_LIMIT,
    ) {
        Ok(_) => panic!("combined sibling expansion should exceed document budget"),
        Err(error) => error.to_string(),
    };
    assert!(error.contains("POST /second"), "{error}");
    assert!(
        error.contains("cumulative schema reference materialization budget exceeded"),
        "{error}"
    );
    assert!(error.contains("estimated bytes"), "{error}");
}

fn bare_reference_document(paths: &[&str]) -> SpecDocument {
    let mut path_items = Map::new();
    for path in paths {
        path_items.insert(
            (*path).to_string(),
            serde_json::json!({
                "post": {
                    "operationId": path.trim_start_matches('/'),
                    "requestBody": {
                        "required": true,
                        "content": {
                            "application/json": {
                                "schema": {"$ref": "#/components/schemas/Payload"}
                            }
                        }
                    },
                    "responses": {"200": {"description": "ok"}}
                }
            }),
        );
    }
    SpecDocument::from_value(serde_json::json!({
        "openapi": "3.0.1",
        "paths": path_items,
        "components": {"schemas": {"Payload": {"type": "string"}}}
    }))
    .unwrap()
}

/// A bare `$ref` retains its target: the compacted definition is published
/// under the operation's `$defs`, so collection charges the shared document
/// budget. One operation fits a tight budget, but each operation retains a
/// fresh copy, so the cumulative document fails — the bare-reference analog
/// of the sibling-expansion budget test.
#[test]
fn bare_reference_retention_uses_shared_document_budget_across_operations() {
    harnx_core::require_nextest();
    const VALUE_LIMIT: usize = 1_000;
    const BYTE_LIMIT: usize = 512;

    // Each operation fits this budget on its own.
    for path in ["/first", "/second"] {
        let (operations, used) =
            budgeted_normalize(&bare_reference_document(&[path]), VALUE_LIMIT, BYTE_LIMIT).unwrap();
        assert_eq!(operations.len(), 1);
        assert!(used.values > 0, "{path} must charge bare-ref retention");
        assert!(used.bytes > 0, "{path} must charge estimated bytes");
        assert!(used.bytes < BYTE_LIMIT);
        assert!(used.bytes.saturating_mul(2) > BYTE_LIMIT);
    }

    // Together they exceed it: the second operation's retained copy fails.
    let error = match budgeted_normalize(
        &bare_reference_document(&["/first", "/second"]),
        VALUE_LIMIT,
        BYTE_LIMIT,
    ) {
        Ok(_) => panic!("combined bare-reference retention should exceed document budget"),
        Err(error) => error.to_string(),
    };
    assert!(error.contains("POST /second"), "{error}");
    assert!(
        error.contains("cumulative schema reference materialization budget exceeded"),
        "{error}"
    );
    assert!(error.contains("#/components/schemas/Payload"), "{error}");
}

/// A document whose operations share a large request-body component by
/// enclosing `$ref`. The component's schema is inline (no schema-level
/// `$ref`), so before the R1b fix nothing charged for it.
fn shared_request_body_document(paths: &[&str]) -> SpecDocument {
    let component = json!({
        "required": true,
        "content": {"application/json": {"schema": shared_object_schema()}}
    });
    shared_component_document(paths, "post", "requestBodies", component, |path| {
        json!({
            "operationId": path.trim_start_matches('/'),
            "requestBody": {"$ref": "#/components/requestBodies/Shared"},
            "responses": {"200": {"description": "ok"}}
        })
    })
}

fn shared_object_schema() -> Value {
    let mut properties = Map::new();
    for index in 0..24 {
        properties.insert(
            format!("field{index}"),
            json!({"type": "string", "minLength": 1}),
        );
    }
    json!({"type": "object", "properties": properties})
}

fn shared_component_document(
    paths: &[&str],
    method: &str,
    component_name: &str,
    component: Value,
    build_operation: impl Fn(&str) -> Value,
) -> SpecDocument {
    let mut path_items = Map::new();
    for path in paths {
        let mut path_item = Map::new();
        path_item.insert(method.to_string(), build_operation(path));
        path_items.insert((*path).to_string(), Value::Object(path_item));
    }
    let mut components = Map::new();
    components.insert(component_name.to_string(), json!({"Shared": component}));
    SpecDocument::from_value(json!({
        "openapi": "3.0.1",
        "paths": path_items,
        "components": components
    }))
    .unwrap()
}

/// A shared request-body component with a large inline schema and a wildcard
/// text entry alongside the concrete JSON entry, so the published body uses
/// the multi-variant envelope.
fn shared_wildcard_request_body_document(paths: &[&str]) -> SpecDocument {
    let mut path_items = Map::new();
    for path in paths {
        path_items.insert(
            (*path).to_string(),
            serde_json::json!({
                "post": {
                    "operationId": path.trim_start_matches('/'),
                    "requestBody": {"$ref": "#/components/requestBodies/Shared"},
                    "responses": {"200": {"description": "ok"}}
                }
            }),
        );
    }
    let mut properties = serde_json::Map::new();
    for index in 0..24 {
        properties.insert(
            format!("field{index}"),
            serde_json::json!({"type": "string", "minLength": 1}),
        );
    }
    let schema = serde_json::json!({"type": "object", "properties": properties});
    SpecDocument::from_value(serde_json::json!({
        "openapi": "3.0.1",
        "paths": path_items,
        "components": {"requestBodies": {"Shared": {
            "required": true,
            "content": {"application/json": {"schema": schema}, "text/*": {"schema": schema}}
        }}}
    }))
    .unwrap()
}

/// Sum the cost of the request-body schema copies a normalized operation
/// actually retains: every media branch's `source_schema`, the body input
/// built from them, and the assembled operation input's `body` property.
///
/// Measured from the published outputs, not derived from the copy-count
/// constants, so a missing or extra retained schema copy moves this number.
/// Envelope wrappers ride along inside the body-input measurements, which
/// only makes the covered assertion stricter.
fn measured_retained_body_copies(operation: &NormalizedOperation) -> MaterializationCost {
    let body = operation.body.as_ref().expect("body present");
    let mut total = MaterializationCost::default();
    for branch in &body.branches {
        total.add(crate::compact::materialization::retained_value_cost(
            &branch.source_schema,
        ));
    }
    let body_input = match &body.input {
        crate::envelope::BodyInput::Direct(schema) => schema,
        crate::envelope::BodyInput::Envelope(schema) => schema,
    };
    total.add(crate::compact::materialization::retained_value_cost(
        body_input,
    ));
    total.add(crate::compact::materialization::retained_value_cost(
        &operation.input_schema["properties"]["body"],
    ));
    total
}

/// The enclosing `requestBody` `$ref` must reserve at least what the
/// operation actually retains — measured from the published branches, body
/// input and assembled input — and the shared component cannot fan out
/// across operations without failing the shared budget cumulatively. Covers
/// the single-concrete-media direct shape and the wildcard + concrete
/// multi-media envelope shape.
#[test]
fn shared_request_body_reference_reserves_measured_retained_copies() {
    harnx_core::require_nextest();
    for (document, two_op_document, label) in [
        (
            shared_request_body_document(&["/first"]),
            shared_request_body_document(&["/first", "/second"]),
            "concrete media",
        ),
        (
            shared_wildcard_request_body_document(&["/first"]),
            shared_wildcard_request_body_document(&["/first", "/second"]),
            "wildcard + concrete media",
        ),
    ] {
        let (operations, used) = budgeted_normalize(&document, 1_000_000, usize::MAX / 4).unwrap();
        assert_eq!(operations.len(), 1);
        let measured = measured_retained_body_copies(&operations[0]);
        assert!(
            measured.values > 0 && measured.bytes > 0,
            "{label}: expected retained body copies"
        );
        assert!(
            used.bytes >= measured.bytes,
            "{label}: reserve {} bytes must cover the measured retained copies {}",
            used.bytes,
            measured.bytes
        );
        assert!(
            used.values >= measured.values,
            "{label}: reserve {} values must cover the measured retained copies {}",
            used.values,
            measured.values
        );
        let body = operations[0].body.as_ref().unwrap();
        match label {
            "concrete media" => {
                assert_eq!(body.branches.len(), 1, "{label}: one branch");
                assert!(
                    matches!(body.input, crate::envelope::BodyInput::Direct(_)),
                    "{label}"
                );
            }
            _ => {
                assert_eq!(body.branches.len(), 2, "{label}: both entries retained");
                assert!(
                    matches!(body.input, crate::envelope::BodyInput::Envelope(_)),
                    "{label}"
                );
            }
        }

        // The same document fits again with a budget derived from the
        // measured reserve, and the two-operation fan-out exceeds it.
        let budget = used.bytes + used.bytes / 2;
        let (operations, used_again) = budgeted_normalize(&document, 1_000_000, budget).unwrap();
        assert_eq!(operations.len(), 1);
        assert_eq!(used_again.values, used.values);
        assert_eq!(used_again.bytes, used.bytes);
        let error = match budgeted_normalize(&two_op_document, 1_000_000, budget) {
            Ok(_) => panic!("{label}: shared requestBody fan-out should exceed the budget"),
            Err(error) => error.to_string(),
        };
        assert!(error.contains("POST /second"), "{label}: {error}");
        assert!(
            error.contains("#/components/requestBodies/Shared"),
            "{label}: {error}"
        );
        assert!(
            error.contains("cumulative schema reference materialization budget exceeded"),
            "{label}: {error}"
        );
    }
}

/// A document whose operations share a large parameter component by enclosing
/// `$ref`. Like the request-body case, the inline schema never reaches the
/// schema-level compactor charges on its own.
fn shared_parameter_document(paths: &[&str]) -> SpecDocument {
    let component = json!({
        "name": "shared",
        "in": "query",
        "required": true,
        "schema": shared_object_schema()
    });
    shared_component_document(paths, "get", "parameters", component, |path| {
        json!({
            "operationId": path.trim_start_matches('/'),
            "parameters": [{"$ref": "#/components/parameters/Shared"}],
            "responses": {"200": {"description": "ok"}}
        })
    })
}

/// The parameter analog: one shared parameter component fits once, and the
/// per-operation retained copies fail the shared budget cumulatively.
#[test]
fn shared_parameter_reference_charges_retained_copies_cumulatively() {
    harnx_core::require_nextest();
    let document = shared_parameter_document(&["/first"]);
    let (operations, used) = budgeted_normalize(&document, 1_000_000, usize::MAX / 4).unwrap();
    assert_eq!(operations.len(), 1);
    // Exactly the raw parameter's cost times its retained copies: the
    // verbatim parameter, its compacted schema, and the published copy.
    let component = &document.root["components"]["parameters"]["Shared"];
    let expected = crate::compact::materialization::retained_value_cost(component)
        .multiply(crate::compact::materialization::PARAMETER_COPY_COUNT);
    assert_eq!(used.values, expected.values);
    assert_eq!(used.bytes, expected.bytes);

    let (operations, used_again) =
        budgeted_normalize(&document, 1_000_000, used.bytes + used.bytes / 2).unwrap();
    assert_eq!(operations.len(), 1);
    assert_eq!(used_again.values, used.values);
    assert_eq!(used_again.bytes, used.bytes);
    let error = match budgeted_normalize(
        &shared_parameter_document(&["/first", "/second"]),
        1_000_000,
        used.bytes + used.bytes / 2,
    ) {
        Ok(_) => panic!("shared parameter fan-out should exceed the document budget"),
        Err(error) => error.to_string(),
    };
    assert!(error.contains("GET /second"), "{error}");
    assert!(error.contains("#/components/parameters/Shared"), "{error}");
    assert!(
        error.contains("cumulative schema reference materialization budget exceeded"),
        "{error}"
    );
}

fn swagger_consumes_document(paths: &[&str], consumes: &[&str], schema: &Value) -> SpecDocument {
    let path_items: Map<String, Value> = paths
        .iter()
        .map(|path| {
            let item = serde_json::json!({
                "post": {
                    "parameters": [{"name": "payload", "in": "body", "schema": schema}],
                    "responses": {"200": {"description": "ok"}}
                }
            });
            (path.to_string(), item)
        })
        .collect();
    SpecDocument::from_value(serde_json::json!({
        "swagger": "2.0",
        "consumes": consumes,
        "paths": path_items
    }))
    .unwrap()
}

const SWAGGER_JSON_MEDIA: &[&str] = &["application/json", "application/vnd.example+json"];

fn assert_swagger_consumes_budget_error(error: SpecError, operation: &str) {
    let error = error.to_string();
    assert!(error.contains(operation), "{error}");
    assert!(error.contains("Swagger 2.0 consumes"), "{error}");
    assert!(
        error.contains("cumulative schema materialization budget exceeded"),
        "{error}"
    );
    assert!(error.contains("estimated bytes"), "{error}");
}

#[test]
fn swagger_consumes_materialization_charges_each_media_and_publication() {
    harnx_core::require_nextest();

    // Inline, with no $refs: only consumes fan-out should charge this schema.
    let schema = json!({"type": "string", "enum": ["v".repeat(1024)]});
    let one_branch = retained_value_cost(&schema).multiply(3);
    for media in [&SWAGGER_JSON_MEDIA[..1], &[]] {
        let document = swagger_consumes_document(&["/upload"], media, &schema);
        let (operations, used) = budgeted_normalize(&document, 1_000, one_branch.bytes).unwrap();
        assert_eq!(used.values, one_branch.values);
        assert_eq!(used.bytes, one_branch.bytes);
        assert_eq!(operations[0].body.as_ref().unwrap().branches.len(), 1);
        assert_eq!(operations[0].input_schema["properties"]["body"], schema);
    }

    let document = swagger_consumes_document(&["/upload"], SWAGGER_JSON_MEDIA, &schema);
    let two_branches = one_branch.multiply(2);
    for (values, bytes) in [
        (1_000, two_branches.bytes - 1),
        (two_branches.values - 1, two_branches.bytes),
    ] {
        let error = budgeted_normalize(&document, values, bytes).unwrap_err();
        assert_swagger_consumes_budget_error(error, "POST /upload");
    }

    let (operations, used) =
        budgeted_normalize(&document, two_branches.values, two_branches.bytes).unwrap();
    assert_eq!(used.values, two_branches.values);
    assert_eq!(used.bytes, two_branches.bytes);
    let variants = operations[0].input_schema["properties"]["body"]["anyOf"]
        .as_array()
        .unwrap();
    assert_eq!(variants.len(), 2);
    for variant in variants {
        assert_eq!(variant["properties"]["value"], schema);
    }
}

#[test]
fn swagger_consumes_materialization_reserves_both_wildcard_payloads() {
    harnx_core::require_nextest();

    let schema = json!({"type": "string", "minLength": 3});
    // `text/*` can also match concrete +json types. Both variants keep the
    // inline string schema; media parameters and case do not affect this.
    let media = ["TEXT/*; charset=utf-8"];
    let document = swagger_consumes_document(&["/upload"], &media, &schema);
    let expected = retained_value_cost(&schema).multiply(5);
    let error = budgeted_normalize(&document, 1_000, expected.bytes - 1).unwrap_err();
    assert_swagger_consumes_budget_error(error, "POST /upload");

    let (operations, used) = budgeted_normalize(&document, 1_000, expected.bytes).unwrap();
    assert_eq!(used.values, expected.values);
    assert_eq!(used.bytes, expected.bytes);
    let variants = operations[0].input_schema["properties"]["body"]["anyOf"]
        .as_array()
        .unwrap();
    assert_eq!(variants.len(), 2);
    assert_eq!(variants[0]["properties"]["value"], schema);
    assert_eq!(variants[1]["properties"]["text"], schema);
}

#[test]
fn swagger_consumes_materialization_uses_remaining_document_budget() {
    harnx_core::require_nextest();

    let schema = json!({"type": "string", "enum": ["v".repeat(1024)]});
    let one_operation = retained_value_cost(&schema).multiply(6);
    let byte_limit = one_operation.bytes * 2 - 1;
    for path in ["/first", "/second"] {
        let document = swagger_consumes_document(&[path], SWAGGER_JSON_MEDIA, &schema);
        let (operations, used) = budgeted_normalize(&document, 1_000, byte_limit).unwrap();
        assert_eq!(operations.len(), 1);
        assert_eq!(used.bytes, one_operation.bytes);
    }

    let document = swagger_consumes_document(&["/first", "/second"], SWAGGER_JSON_MEDIA, &schema);
    let error = budgeted_normalize(&document, 1_000, byte_limit).unwrap_err();
    assert_swagger_consumes_budget_error(error, "POST /second");
}

#[test]
fn jira_catalog_fits_default_reference_materialization_budget() {
    harnx_core::require_nextest();
    let document =
        SpecDocument::parse(include_bytes!("../../tests/fixtures/jira-swagger-v3.json")).unwrap();
    let schemes = SecuritySchemes::collect(&document).unwrap();
    let mut namer = Namer::new("jira").unwrap();
    let mut diagnostics = NormalizeDiagnostics::default();
    let (operations, used) = normalize_document_with_budget(
        &document,
        &mut namer,
        &schemes,
        &mut diagnostics,
        MaterializationBudget::new(
            crate::compact::materialization::DEFAULT_MATERIALIZATION_VALUE_BUDGET,
            crate::compact::materialization::DEFAULT_MATERIALIZATION_BYTE_BUDGET,
        ),
    )
    .unwrap();

    assert_eq!(operations.len(), 630);
    assert_eq!(diagnostics.schema.len(), 3);
    assert!(used.values < crate::compact::materialization::DEFAULT_MATERIALIZATION_VALUE_BUDGET);
    assert!(used.bytes < crate::compact::materialization::DEFAULT_MATERIALIZATION_BYTE_BUDGET);
    println!(
        "Jira reference materialization charged {} / {} values and {} / {} estimated bytes",
        used.values,
        crate::compact::materialization::DEFAULT_MATERIALIZATION_VALUE_BUDGET,
        used.bytes,
        crate::compact::materialization::DEFAULT_MATERIALIZATION_BYTE_BUDGET
    );
}
