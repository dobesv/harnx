//! Compatibility across stable specification lines and their schema semantics.

use std::sync::Arc;

use harnx_openapi_tools::{
    dispatch::{DispatchConfig, Dispatcher},
    select_operations, Catalog, SpecDocument,
};
use harnx_toolset::Toolset;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use crate::dispatch_recorder::{MockRecorder, PlannedResponse};

fn body_document(version: &str, schema: Value) -> Value {
    json!({"openapi": version, "paths": {"/items": {"post": {
        "operationId": "send", "requestBody": {"required": true,
            "content": {"application/json": {"schema": schema}}},
        "responses": {"204": {"description": "Accepted"}}
    }}}})
}

fn catalog(root: Value) -> Catalog {
    Catalog::build(&SpecDocument::from_value(root).unwrap(), "versions").unwrap()
}

fn validator(root: Value) -> jsonschema::Validator {
    let catalog = catalog(root);
    jsonschema::validator_for(&catalog.operations[0].input_schema).unwrap()
}

#[test]
fn all_released_versions_build_equivalent_json_and_yaml_catalogs() {
    harnx_core::require_nextest();
    for version in [
        "3.0.0", "3.0.1", "3.0.2", "3.0.3", "3.0.4", "3.1.0", "3.1.1", "3.1.2", "3.2.0", "3.2.1",
    ] {
        let source = body_document(version, json!({"type": "string"}));
        let json_document = SpecDocument::from_json(&serde_json::to_vec(&source).unwrap()).unwrap();
        let yaml_document =
            SpecDocument::from_yaml(serde_yaml::to_string(&source).unwrap().as_bytes()).unwrap();
        let json_catalog = Catalog::build(&json_document, "versions").unwrap();
        let yaml_catalog = Catalog::build(&yaml_document, "versions").unwrap();
        assert_eq!(json_catalog.spec_version, version);
        assert_eq!(json_catalog.tool_specs(), yaml_catalog.tool_specs());
        assert_eq!(json_catalog.operations.len(), 1);
    }
}

#[test]
fn modern_nullability_and_ref_siblings_keep_all_constraints() {
    harnx_core::require_nextest();
    for version in ["3.1.2", "3.2.1"] {
        let mut root = body_document(
            version,
            json!({
                "$ref": "#/components/schemas/Count", "minimum": 2, "maximum": 100
            }),
        );
        root["components"] = json!({"schemas": {"Count": {"type": "integer", "maximum": 5}}});
        let validate = validator(root);
        assert!(validate.is_valid(&json!({"body": 3})));
        for body in [json!(1), json!(6), Value::Null] {
            assert!(
                !validate.is_valid(&json!({"body": body})),
                "{version}: {body}"
            );
        }
        let validate = validator(body_document(version, json!({"type": ["string", "null"]})));
        assert!(validate.is_valid(&json!({"body": null})));
        let validate = validator(body_document(
            version,
            json!({"type": "string", "nullable": true}),
        ));
        assert!(!validate.is_valid(&json!({"body": null})));
    }
    let legacy = validator(body_document(
        "3.0.4",
        json!({"type": "string", "nullable": true}),
    ));
    assert!(legacy.is_valid(&json!({"body": null})));
}

#[test]
fn modern_schema_positions_rewrite_refs_and_enforce_2020_12() {
    harnx_core::require_nextest();
    for version in ["3.1.2", "3.2.1"] {
        let mut root = body_document(
            version,
            json!({
                "type": "object",
                "properties": {"tuple": {"type": "array", "prefixItems": [
                    {"$ref": "#/components/schemas/Name"}, {"type": "integer", "exclusiveMinimum": 0}
                ], "items": false}},
                "unevaluatedProperties": {"$ref": "#/components/schemas/Name"}
            }),
        );
        root["components"] = json!({"schemas": {"Name": {"type": "string", "minLength": 2}}});
        let validate = validator(root);
        assert!(validate.is_valid(&json!({"body": {"tuple": ["ok", 1], "extra": "ok"}})));
        for body in [
            json!({"tuple": ["x", 1]}),
            json!({"tuple": ["ok", 0]}),
            json!({"extra": 1}),
            json!({"tuple": ["ok", 1, 2]}),
        ] {
            assert!(
                !validate.is_valid(&json!({"body": body})),
                "{version}: {body}"
            );
        }
        let mut root = body_document(
            version,
            json!({"type": "array", "contains": true,
            "unevaluatedItems": {"$ref": "#/components/schemas/Never"}}),
        );
        root["components"] = json!({"schemas": {"Never": false}});
        assert!(validator(root).is_valid(&json!({"body": [1]})));
    }
}

#[test]
fn boolean_reference_targets_and_recursive_siblings_are_preserved() {
    harnx_core::require_nextest();
    let mut root = body_document(
        "3.2.1",
        json!({"$ref": "#/components/schemas/Never", "type": "string"}),
    );
    root["components"] = json!({"schemas": {"Never": false}});
    assert!(!validator(root).is_valid(&json!({"body": "anything"})));
    let mut root = body_document("3.1.2", json!({"$ref": "#/components/schemas/Node"}));
    root["components"] = json!({"schemas": {"Node": {"type": "object", "properties": {
        "child": {"$ref": "#/components/schemas/Node", "required": ["name"]},
        "name": {"type": "string"}
    }}}});
    let validate = validator(root);
    assert!(validate.is_valid(&json!({"body": {"child": {"name": "ok"}}})));
    assert!(!validate.is_valid(&json!({"body": {"child": {}}})));
}

#[test]
fn unsupported_dialects_and_reference_scopes_fail_with_context() {
    harnx_core::require_nextest();
    for key in ["$schema", "$id", "$anchor", "$dynamicRef", "$dynamicAnchor"] {
        let mut schema = json!({"type": "string"});
        schema[key] = json!("https://example.invalid/custom");
        let document = SpecDocument::from_value(body_document("3.2.1", schema)).unwrap();
        let error = Catalog::build(&document, "versions")
            .unwrap_err()
            .to_string();
        assert!(error.contains("POST /items"), "{error}");
    }
    let mut root = body_document("3.1.2", json!({}));
    root["jsonSchemaDialect"] = json!("http://json-schema.org/draft-04/schema#");
    let error = Catalog::build(&SpecDocument::from_value(root).unwrap(), "versions").unwrap_err();
    assert!(error.to_string().contains("jsonSchemaDialect"));
    for dialect in [
        "https://json-schema.org/draft/2020-12/schema",
        "https://spec.openapis.org/oas/3.1/dialect/base",
        "https://spec.openapis.org/oas/3.2/dialect/2026-02-26",
    ] {
        let mut root = body_document("3.2.1", json!({"$schema": dialect, "type": "string"}));
        root["jsonSchemaDialect"] = json!(dialect);
        assert!(validator(root).is_valid(&json!({"body": "ok"})));
    }
}

#[tokio::test]
async fn query_and_additional_methods_select_and_dispatch_verbatim() {
    harnx_core::require_nextest();
    let mock = MockRecorder::spawn_http(Arc::new(|_| {
        PlannedResponse::empty("204 No Content", vec![])
    }))
    .await;
    let mut root = body_document("3.2.1", json!({"type": "object"}));
    let operation = root["paths"]["/items"]["post"].take();
    root["paths"]["/items"] = json!({"query": operation.clone(), "additionalOperations": {
        "COPY": {"operationId": "copy"}, "custom-Method": {"operationId": "custom"}
    }});
    let document = SpecDocument::from_value(root).unwrap();
    let all = Catalog::build(&document, "versions").unwrap();
    for selector in [
        "id:custom",
        "route:CUSTOM-METHOD /items",
        "route:QUERY /items",
    ] {
        assert_eq!(
            select_operations(&all, &document, &[selector.into()])
                .unwrap()
                .operations
                .len(),
            1
        );
    }
    assert!(all
        .operations
        .iter()
        .find(|op| op.method == "query")
        .unwrap()
        .is_read_only());
    let mut config = DispatchConfig {
        base_url: Some(mock.url("")),
        ..Default::default()
    };
    config.allow_destination("127.0.0.1", Some(mock.port));
    let dispatcher = Dispatcher::new(all, config).unwrap();
    for (name, args) in [
        ("send", json!({"body": {}})),
        ("copy", json!({})),
        ("custom", json!({})),
    ] {
        dispatcher
            .invoke(name, args, CancellationToken::new())
            .await
            .unwrap();
    }
    let methods: Vec<_> = mock
        .requests()
        .into_iter()
        .map(|request| request.method)
        .collect();
    assert_eq!(methods, ["QUERY", "COPY", "custom-Method"]);
}

#[test]
fn new_methods_require_3_2_and_cannot_shadow_fixed_methods() {
    harnx_core::require_nextest();
    for (version, path_item) in [
        ("3.1.2", json!({"query": {}})),
        ("3.0.4", json!({"additionalOperations": {"COPY": {}}})),
        ("3.2.1", json!({"additionalOperations": {"GET": {}}})),
        ("3.2.1", json!({"additionalOperations": {"get": {}}})),
        ("3.2.1", json!({"additionalOperations": {"bad method": {}}})),
        ("3.2.1", json!({"additionalOperations": []})),
    ] {
        let document =
            SpecDocument::from_value(json!({"openapi": version, "paths": {"/items": path_item}}))
                .unwrap();
        let error = Catalog::build(&document, "versions")
            .unwrap_err()
            .to_string();
        assert!(error.contains("path /items"), "{error}");
    }
}

#[test]
fn streaming_and_positional_request_encodings_fail_before_dispatch() {
    harnx_core::require_nextest();
    for key in ["itemSchema", "prefixEncoding", "itemEncoding"] {
        let mut root = body_document("3.2.1", json!({}));
        root["paths"]["/items"]["post"]["requestBody"]["content"]["application/json"][key] =
            json!({});
        let document = SpecDocument::from_value(root).unwrap();
        let error = Catalog::build(&document, "versions")
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(key) && error.contains("POST /items"),
            "{error}"
        );
    }
}

#[test]
fn referenced_or_malformed_request_media_fail_instead_of_losing_constraints() {
    harnx_core::require_nextest();
    for entry in [
        json!({"$ref": "#/components/mediaTypes/Json"}),
        Value::Null,
        json!(false),
    ] {
        let mut root = body_document("3.2.1", json!({}));
        root["components"] = json!({"mediaTypes": {"Json": {"itemSchema": {"type": "string"}}}});
        root["paths"]["/items"]["post"]["requestBody"]["content"]["application/json"] = entry;
        let document = SpecDocument::from_value(root).unwrap();
        let error = Catalog::build(&document, "versions")
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("POST /items") && error.contains("request media"),
            "{error}"
        );
    }
}

#[test]
fn reference_siblings_drive_form_requiredness_and_binary_media_detection() {
    harnx_core::require_nextest();
    for media in ["application/x-www-form-urlencoded", "multipart/form-data"] {
        let mut root = body_document("3.2.1", json!({}));
        root["components"] = json!({"schemas": {"Base": {"type": "object", "properties": {
            "base": {"type": "string"}}, "required": ["base"]}}});
        root["paths"]["/items"]["post"]["requestBody"]["content"] = json!({(media): {"schema": {
            "$ref": "#/components/schemas/Base", "properties": {"extra": {"type": "string"}}, "required": ["extra"]
        }}});
        let validate = validator(root);
        let encoding = if media.starts_with("multipart") {
            "multipart"
        } else {
            "form"
        };
        let payload = if encoding == "multipart" {
            "parts"
        } else {
            "fields"
        };
        let mut body = json!({"content_type": media, "encoding": encoding});
        body[payload] = if encoding == "multipart" {
            json!([{"name": "base", "text": "a"}, {"name": "extra", "text": "b"}])
        } else {
            json!([{"name": "base", "value": "a"}, {"name": "extra", "value": "b"}])
        };
        assert!(validate.is_valid(&json!({"body": body})), "{media}");
        body[payload].as_array_mut().unwrap().pop();
        assert!(!validate.is_valid(&json!({"body": body})), "{media}");
    }
    let mut root = body_document("3.1.2", json!({}));
    root["components"] = json!({"schemas": {"Plain": {"type": "string"}}});
    root["paths"]["/items"]["post"]["requestBody"]["content"] = json!({"*/*": {"schema": {
        "$ref": "#/components/schemas/Plain", "format": "binary"
    }}});
    let validate = validator(root);
    assert!(!validate.is_valid(
        &json!({"body": {"content_type": "application/json", "encoding": "json", "value": "wrong"}})
    ));
    assert!(validate.is_valid(&json!({"body": {"content_type": "application/octet-stream", "encoding": "base64", "base64": "AQI="}})));
}

#[test]
fn text_media_keeps_type_and_constraints_from_reference_siblings() {
    harnx_core::require_nextest();
    let mut root = body_document("3.2.1", json!({}));
    root["components"] = json!({"schemas": {"Base": {"minLength": 3}}});
    root["paths"]["/items"]["post"]["requestBody"]["content"] = json!({"text/plain": {"schema": {
        "$ref": "#/components/schemas/Base", "type": "string", "maxLength": 4
    }}});
    let validate = validator(root);
    for (text, valid) in [("ok", false), ("good", true), ("longer", false)] {
        assert_eq!(
            validate.is_valid(
                &json!({"body": {"content_type": "text/plain", "encoding": "text", "text": text}})
            ),
            valid
        );
    }
}
