use super::*;
use serde_json::json;

fn big_json() -> String {
    let items: Vec<_> = (0..1000)
        .map(|i| json!({"id": i, "name": format!("item-{i}"), "tags": ["a", "b"]}))
        .collect();
    serde_json::to_string_pretty(&json!({"items": items, "meta": {"total": 1000}})).unwrap()
}

fn samples() -> Vec<String> {
    let mut log = String::new();
    for i in 0..2000 {
        log.push_str(&format!("[INFO] line {i} héllo wörld ✓\n"));
    }
    let mut mixed = String::from("Run summary\n\n");
    for i in 0..200 {
        mixed.push_str(&format!(
            "[INFO] step {i}\n{{\"step\": {i}, \"ok\": true}}\n\n"
        ));
    }
    let mut markdown = String::from("# Report\n\n");
    for i in 0..300 {
        markdown.push_str(&format!(
            "## Part {i}\n\n```json\n{{\"part\": {i}}}\n```\n\n"
        ));
    }
    let ndjson: String = (0..2000)
        .map(|i| format!("{{\"n\": {i}, \"msg\": \"record {i}\"}}\n"))
        .collect();
    vec![big_json(), log, mixed, markdown, ndjson, "é".repeat(5000)]
}

#[test]
fn preview_never_exceeds_budget() {
    let args = json!({"url": "cid:media:test"});
    let recovery = Recovery {
        tool: "attachment_read",
        args: &args,
    };
    for source in samples() {
        for budget in [0, 1, 7, 40, 120, 300, 700, 1500, 4096, 16_384, 65_536] {
            for recover in [None, Some(&recovery)] {
                let output = preview(&source, &FormatHint::default(), budget, recover);
                assert!(
                    output.len() <= budget,
                    "budget {budget} exceeded ({} bytes) with recovery={}",
                    output.len(),
                    recover.is_some()
                );
            }
        }
    }
}

#[test]
fn preview_with_recovery_outlines_large_json() {
    let source = big_json();
    let args = json!({"url": "cid:media:test"});
    let recovery = Recovery {
        tool: "attachment_read",
        args: &args,
    };
    let output = preview(&source, &FormatHint::default(), 8192, Some(&recovery));
    assert!(output.contains("array[1000]"), "{output}");
    assert!(output.contains("\"/items\""), "{output}");
    assert!(output.contains("cid:media:test"), "{output}");
    assert!(output.contains("\"language\":\"json\""), "{output}");
}

#[test]
fn preview_without_recovery_summarizes_json_without_ids() {
    let source = big_json();
    let output = preview(&source, &FormatHint::default(), 2048, None);
    assert!(output.starts_with("[Original not retained"), "{output}");
    assert!(output.contains("\"items\": array[1000]"), "{output}");
    assert!(output.contains("\"meta\": object{1}"), "{output}");
    assert!(!output.contains("v3-"), "{output}");
}

#[test]
fn preview_without_recovery_or_structure_is_head_tail() {
    let source = samples().remove(1);
    let output = preview(&source, &FormatHint::default(), 1024, None);
    assert!(output.starts_with("[INFO] line 0 "), "{output}");
    assert!(output.contains("original not retained"), "{output}");
    assert!(
        output
            .trim_end()
            .ends_with("[INFO] line 1999 héllo wörld ✓"),
        "{output}"
    );
}

#[test]
fn preview_head_tail_with_recovery_names_omitted_byte_range() {
    let source = samples().remove(1);
    let args = json!({"url": "cid:media:log"});
    let recovery = Recovery {
        tool: "attachment_read",
        args: &args,
    };
    let output = preview(&source, &FormatHint::default(), 1024, Some(&recovery));
    assert!(output.contains("\"byte_offset\":"), "{output}");
    assert!(output.contains("cid:media:log"), "{output}");
}

#[test]
fn head_tail_with_recovery_keeps_both_ends_within_budget() {
    // Multi-digit lengths: the omitted count appears twice in the notice
    // (text and `byte_limit`), so a short reserve spilled past the budget and
    // the final clip cut the tail.
    let source = format!("bridge START{}bridge END", "x".repeat(240_002));
    let args = json!({"url": "cid:media:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"});
    let recovery = Recovery {
        tool: "attachment_read",
        args: &args,
    };
    for budget in [300, 512, 1000, 4096, 9999, 65_536] {
        let output = head_tail::head_tail(&source, budget, Some(&recovery));
        assert!(output.len() <= budget, "{budget}: {} bytes", output.len());
        assert!(output.starts_with("bridge START"), "{budget}: {output}");
        assert!(output.ends_with("bridge END"), "{budget}: {output}");
        assert!(output.contains("\"byte_limit\":"), "{output}");
    }
}

#[test]
fn small_source_is_returned_unchanged() {
    assert_eq!(
        preview("{\"a\":1}", &FormatHint::default(), 100, None),
        "{\"a\":1}"
    );
}
