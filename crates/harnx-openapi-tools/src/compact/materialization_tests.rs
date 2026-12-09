use super::*;
use serde_json::json;

#[test]
fn modern_reference_siblings_are_bounded_before_retention() {
    harnx_core::require_nextest();
    let root = json!({"openapi": "3.2.1", "components": {"schemas": {"Text": {"type": "string"}}}});
    let schema = json!({"$ref": "#/components/schemas/Text", "const": "x".repeat(4096)});
    let mut compactor = SchemaCompactor::with_budget(&root, "POST /bounded", 1000, 1024);
    let error = compactor.compact(&schema).unwrap_err().to_string();
    assert!(
        error.contains("POST /bounded") && error.contains("budget exceeded"),
        "{error}"
    );
    assert!(compactor.finish().is_err());
}

#[test]
fn sibling_reference_expansion_stops_at_cumulative_budget() {
    harnx_core::require_nextest();
    let mut schemas = serde_json::Map::new();
    schemas.insert("Leaf".to_string(), json!({"type": "string"}));
    for level in 0..24 {
        let previous = if level == 0 {
            "Leaf".to_string()
        } else {
            format!("Level{}", level - 1)
        };
        schemas.insert(
            format!("Level{level}"),
            json!({
                "allOf": [
                    {"$ref": format!("#/components/schemas/{previous}"), "minLength": level + 1},
                    {"$ref": format!("#/components/schemas/{previous}"), "maxLength": 100 - level}
                ]
            }),
        );
    }
    let root = json!({"components": {"schemas": schemas}});
    let top = json!({"$ref": "#/components/schemas/Level23", "maxLength": 200});
    let mut compactor = SchemaCompactor::with_budget(&root, "POST /bounded", 256, 1024 * 1024);
    let error = compactor.compact(&top).unwrap_err().to_string();
    assert!(error.contains("POST /bounded"), "{error}");
    assert!(error.contains("#/components/schemas/Level"), "{error}");
    assert!(error.contains("budget exceeded"), "{error}");
    assert!(error.contains("256 JSON values"), "{error}");

    let reuse_error = compactor.compact(&json!({"type": "string"})).unwrap_err();
    assert!(reuse_error
        .to_string()
        .contains("cannot be reused after a failed compaction"));
    assert!(compactor.finish().is_err());
}

#[test]
fn retained_utf8_sibling_exhausts_byte_budget_and_poisons_compactor() {
    harnx_core::require_nextest();
    let root = json!({
        "components": {"schemas": {
            "Payload": {"type": "string"}
        }}
    });
    let long_key = "界".repeat(1_024);
    let long_value = "é".repeat(2_048);
    let schema = json!({
        "$ref": "#/components/schemas/Payload",
        (long_key): long_value
    });
    let mut compactor = SchemaCompactor::with_budget(&root, "POST /utf8", 1_000, 4_096);

    let error = compactor.compact(&schema).unwrap_err().to_string();
    assert!(error.contains("POST /utf8"), "{error}");
    // The target's retention (definition plus its publication copy) is
    // charged first; the sibling expansion then charges its own inline copy
    // of the target plus the merged sibling material, and exceeds the rest.
    assert!(
        error.contains("276 / 4096 estimated bytes and 4 / 1000 JSON values used"),
        "{error}"
    );
    assert!(
        error.contains("next expansion needs")
            && error.contains("estimated bytes and 8 JSON values"),
        "{error}"
    );

    let reuse_error = compactor.compact(&json!({"type": "string"})).unwrap_err();
    assert!(reuse_error
        .to_string()
        .contains("cannot be reused after a failed compaction"));
    assert!(compactor.finish().is_err());
}

#[test]
fn discarded_prose_siblings_do_not_expand_collected_reference() {
    harnx_core::require_nextest();
    let root = json!({
        "components": {"schemas": {
            "Large": {"type": "object", "properties": {
                "first": {"type": "string", "minLength": 1},
                "second": {"type": "string", "maxLength": 12}
            }}
        }}
    });
    let mut compactor = SchemaCompactor::with_budget(&root, "POST /prose", 1_000, 100_000);
    let first = compactor
        .compact(&json!({"$ref": "#/components/schemas/Large"}))
        .unwrap();
    // Retention charges once for the whole definition (defs map plus its
    // publication copy), not per reference.
    let charged = compactor.materialization_used();
    let defs = compactor.finish().unwrap();
    let expected = super::materialization::retained_value_cost(&defs["Large"])
        .multiply(super::materialization::TARGET_COPY_COUNT);
    assert!(charged.values > 0 && charged.bytes > 0);
    assert_eq!(charged.values, expected.values);
    assert_eq!(charged.bytes, expected.bytes);

    let mut compactor = SchemaCompactor::with_budget(&root, "POST /prose", 1_000, 100_000);
    let with_prose = compactor
        .compact(&json!({
            "$ref": "#/components/schemas/Large",
            "description": "discarded",
            "x-note": "discarded"
        }))
        .unwrap();

    assert_eq!(first, with_prose);
    assert_eq!(with_prose["$ref"], json!("#/$defs/Large"));
    // Prose-only siblings are dropped, so they add nothing beyond the single
    // retention charge the bare reference already paid.
    assert_eq!(compactor.materialization_used().values, expected.values);
    assert_eq!(compactor.materialization_used().bytes, expected.bytes);
    assert!(compactor.finish().unwrap().contains_key("Large"));
}

#[test]
fn repeated_sibling_references_charge_each_inline_target_copy() {
    harnx_core::require_nextest();
    let root = json!({
        "components": {"schemas": {
            "Big": {"type": "object", "properties": {
                "first": {"type": "string", "minLength": 1},
                "second": {"type": "string", "maxLength": 12}
            }}
        }}
    });
    const REFERENCES: usize = 6;
    let top = json!({"allOf": (0..REFERENCES)
        .map(|_| json!({"$ref": "#/components/schemas/Big", "minLength": 1}))
        .collect::<Vec<_>>()});

    // Exact figures from the same helpers the compactor charges with.
    let mut probe = SchemaCompactor::with_budget(&root, "POST /probe", 1_000_000, 10_000_000);
    probe.compact(&top).unwrap();
    let big = probe.finish().unwrap()["Big"].clone();
    let target = super::materialization::retained_value_cost(&big);
    let sibling_ref = json!({"$ref": "#/components/schemas/Big", "minLength": 1});
    let sibling = super::materialization::retained_object_cost(sibling_ref.as_object().unwrap());
    let retention = target.multiply(super::materialization::TARGET_COPY_COUNT);
    let expansion = {
        let mut cost = target;
        cost.add(sibling.multiply(super::materialization::SIBLING_COPY_COUNT));
        cost
    };

    // A budget that admits the one-time retention plus two inline target
    // copies, plus half of a third, but not the third expansion itself: each
    // sibling-bearing reference must charge its own copy, so the third is
    // rejected before its clone.
    let byte_budget = retention
        .bytes
        .saturating_add(2 * expansion.bytes)
        .saturating_add(expansion.bytes / 2);
    assert!(byte_budget < retention.bytes + 3 * expansion.bytes);
    let mut compactor = SchemaCompactor::with_budget(&root, "POST /repeat", 1_000_000, byte_budget);
    let error = compactor.compact(&top).unwrap_err().to_string();
    assert!(error.contains("POST /repeat"), "{error}");
    assert!(error.contains("budget exceeded"), "{error}");
    assert!(
        error.contains(&format!(
            "next expansion needs {} estimated bytes",
            expansion.bytes
        )),
        "the rejected expansion must be charged the inline target copy too: {error}"
    );
    assert!(compactor.compact(&json!({"type": "string"})).is_err());
    assert!(compactor.finish().is_err());

    // With room for every expansion, the total charged is exactly the
    // one-time retention plus one inline copy per sibling-bearing reference.
    let mut compactor = SchemaCompactor::with_budget(&root, "POST /repeat", 1_000_000, 10_000_000);
    let merged = compactor.compact(&top).unwrap();
    let used = compactor.materialization_used();
    assert_eq!(
        used.values,
        retention
            .values
            .saturating_add(REFERENCES.saturating_mul(expansion.values))
    );
    assert_eq!(
        used.bytes,
        retention
            .bytes
            .saturating_add(REFERENCES.saturating_mul(expansion.bytes))
    );
    assert_eq!(merged["allOf"].as_array().unwrap().len(), REFERENCES);
    let defs = compactor.finish().unwrap();
    assert_eq!(defs.len(), 1, "within-op dedup still collects Big once");
}

#[test]
fn bare_reference_retention_is_charged_and_deduplicated_within_operation() {
    harnx_core::require_nextest();
    let root = json!({
        "components": {"schemas": {
            "Large": {"type": "object", "properties": {
                "first": {"type": "string", "minLength": 1},
                "second": {"type": "string", "maxLength": 12}
            }}
        }}
    });

    // A zero budget cannot retain any definition: collecting the target now
    // charges, so the first bare reference fails instead of passing silently.
    let mut compactor = SchemaCompactor::with_budget(&root, "POST /tight", 0, 0);
    let error = compactor
        .compact(&json!({"$ref": "#/components/schemas/Large"}))
        .unwrap_err()
        .to_string();
    assert!(error.contains("POST /tight"), "{error}");
    assert!(error.contains("budget exceeded"), "{error}");
    assert!(compactor.compact(&json!({"type": "string"})).is_err());

    // Within one operation, repeat bare references reuse the collected
    // definition: the second reference adds no charge.
    let mut compactor = SchemaCompactor::with_budget(&root, "POST /dedup", 1_000, 100_000);
    let first = compactor
        .compact(&json!({"$ref": "#/components/schemas/Large"}))
        .unwrap();
    let after_first = compactor.materialization_used();
    let second = compactor
        .compact(&json!({"$ref": "#/components/schemas/Large"}))
        .unwrap();
    assert_eq!(first, second);
    assert_eq!(compactor.materialization_used().values, after_first.values);
    assert_eq!(compactor.materialization_used().bytes, after_first.bytes);
    let defs = compactor.finish().unwrap();
    assert_eq!(defs.len(), 1);
}
