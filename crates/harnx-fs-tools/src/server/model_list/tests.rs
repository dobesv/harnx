use super::*;
use crate::server::LS_SCAN_HARD_LIMIT;
use rmcp::model::MetaObject;
use serde_json::json;

fn facts() -> ListingFacts {
    ListingFacts::Find {
        max_results: 1000,
        limit_reached: false,
        found_any: true,
    }
}

fn projected(raw: &CallToolResult, content: Vec<ContentBlock>) -> CallToolResult {
    let mut candidate = raw.clone();
    candidate.content = content;
    candidate
}

fn size(result: &CallToolResult) -> usize {
    serde_json::to_vec(result).unwrap().len()
}

fn cuts(rows: &[String]) -> Vec<(usize, usize)> {
    (0..=rows.len())
        .map(|k| {
            let text = rows[..k].join("\n");
            (text.len(), serde_json::to_vec(&text).unwrap().len() - 2)
        })
        .collect()
}

#[test]
fn longest_prefix_matches_exhaustive_serialized_oracle() {
    for count in [1, 9, 10, 11, 99, 100, 101] {
        let rows: Vec<_> = (0..count)
            .map(|i| format!("nested/{i:03}/é-\"\\\t\n{}", "x".repeat(i % 7)))
            .collect();
        for facts in [
            facts(),
            ListingFacts::Find {
                max_results: count,
                limit_reached: true,
                found_any: true,
            },
            ListingFacts::Ls {
                scan_count: LS_SCAN_HARD_LIMIT,
                limit_reached: true,
            },
        ] {
            let mut raw = legacy(&rows, &"long/path/".repeat(100), facts);
            raw.meta = Some(MetaObject(
                serde_json::from_value(json!({"unrelated":"é\\\"\t".repeat(8)})).unwrap(),
            ));
            let row_cuts = cuts(&rows);
            let full_size = size(&raw);
            for cap in (250..full_size)
                .step_by(37)
                .chain([full_size, full_size + 1])
            {
                let expected = if full_size <= cap {
                    Some(raw.content.clone())
                } else {
                    (0..=count)
                        .rev()
                        .map(|k| compact_content(&rows[..k].join("\n"), k, count, facts))
                        .find(|content| size(&projected(&raw, content.clone())) <= cap)
                        .or_else(|| {
                            let minimal = vec![compact_content("", 0, count, facts).remove(0)];
                            (size(&projected(&raw, minimal.clone())) <= cap).then_some(minimal)
                        })
                        .or_else(|| {
                            let minimal = format::facts_only_content(count, facts);
                            (size(&projected(&raw, minimal.clone())) <= cap).then_some(minimal)
                        })
                };
                let actual = choose(&raw, &row_cuts, count, facts, cap);
                match expected {
                    Some(content) => assert_eq!(
                        serde_json::to_value(actual.unwrap().content).unwrap(),
                        serde_json::to_value(content).unwrap(),
                        "count={count} cap={cap}"
                    ),
                    None => assert!(actual.is_err(), "count={count} cap={cap}"),
                }
            }
        }
    }
}

#[test]
// qual:allow(dry, boilerplate) reason: "Explicit enum cases document independent empty and caller-zero contracts."
fn fitting_legacy_bytes_and_count_notices_are_unchanged() {
    for (rows, facts) in [
        (
            vec![],
            ListingFacts::Ls {
                scan_count: 0,
                limit_reached: false,
            },
        ),
        (
            vec![],
            ListingFacts::Find {
                max_results: 1000,
                limit_reached: false,
                found_any: false,
            },
        ),
        (
            vec![],
            ListingFacts::Find {
                max_results: 0,
                limit_reached: true,
                found_any: true,
            },
        ),
        (
            vec!["a/".to_owned(), "b".to_owned()],
            ListingFacts::Ls {
                scan_count: 501,
                limit_reached: true,
            },
        ),
    ] {
        let mut raw = legacy(&rows, "root", facts);
        let before = serde_json::to_vec(&raw).unwrap();
        listing_presentation::present(presenter(&raw, &rows, facts), &mut raw).unwrap();
        assert_eq!(serde_json::to_vec(&raw).unwrap(), before);
    }
}

#[test]
fn giant_unsplittable_first_row_yields_explicit_zero_not_false_empty() {
    let rows = vec!["é\\\"".repeat(DEFAULT_MAX_BYTES), "later-small".to_owned()];
    for facts in [
        facts(),
        ListingFacts::Ls {
            scan_count: LS_SCAN_HARD_LIMIT,
            limit_reached: true,
        },
    ] {
        let mut raw = legacy(&rows, "root", facts);
        listing_presentation::present(presenter(&raw, &rows, facts), &mut raw).unwrap();
        assert!(size(&raw) <= DEFAULT_MAX_BYTES);
        let text = &raw.content[0].as_text().unwrap().text;
        assert!(text.starts_with('['));
        assert!(text.contains("2 count-selected entries withheld for response size"));
        assert!(!text.contains("later-small"));
        assert!(!text.contains("Empty directory"));
        assert!(find_locations(Path::new("root"), text).is_empty());
    }
}

#[test]
fn summary_only_overflow_preserves_all_rows_without_false_omission() {
    let rows = vec!["a".to_owned(), "b".to_owned()];
    let facts = ListingFacts::Ls {
        scan_count: 2,
        limit_reached: false,
    };
    let mut raw = legacy(&rows, &"huge/".repeat(DEFAULT_MAX_BYTES), facts);
    listing_presentation::present(presenter(&raw, &rows, facts), &mut raw).unwrap();
    assert_eq!(raw.content[0].as_text().unwrap().text, "a\nb");
    assert!(raw.content[1]
        .as_text()
        .unwrap()
        .text
        .contains("0 withheld"));
}

#[test]
fn mismatched_shape_fails_closed() {
    let rows = vec!["x".repeat(DEFAULT_MAX_BYTES)];
    let mut raw = legacy(&rows, "root", facts());
    let apply = presenter(&raw, &rows, facts());
    raw.content[0] = ContentBlock::text("different result");
    assert!(listing_presentation::present(apply, &mut raw).is_err());
}

#[test]
fn empty_and_caller_zero_remain_distinct_when_metadata_needs_compact_content() {
    for facts in [
        ListingFacts::Ls {
            scan_count: 0,
            limit_reached: false,
        },
        ListingFacts::Find {
            max_results: 0,
            limit_reached: true,
            found_any: true,
        },
    ] {
        let mut raw = legacy(&[], &"huge".repeat(DEFAULT_MAX_BYTES), facts);
        if matches!(facts, ListingFacts::Find { .. }) {
            raw.meta = Some(MetaObject(
                serde_json::from_value(json!({"padding": "x".repeat(DEFAULT_MAX_BYTES - 400)}))
                    .unwrap(),
            ));
        }
        let chosen = choose(&raw, &[(0, 0)], 0, facts, DEFAULT_MAX_BYTES).unwrap();
        let text = &chosen.content[0].as_text().unwrap().text;
        if matches!(facts, ListingFacts::Ls { .. }) {
            assert!(text.contains("Empty directory"));
        } else {
            assert!(!text.contains("No files found"));
            assert!(text.contains("more matches") || text.contains("Truncated at 0 results"));
        }
    }
}

#[test]
fn legacy_parser_newline_and_leading_bracket_ambiguity_is_not_changed() {
    let root = Path::new("root");
    assert!(find_locations(root, "[real-file]\nnext").is_empty());
    let locations = find_locations(root, "embedded\nnewline\n\n[notice]");
    assert_eq!(locations.len(), 2);
    assert_eq!(locations[1].path, root.join("newline"));
}

#[test]
fn facts_only_minimum_exact_fit_and_one_byte_over_preserve_metadata() {
    let rows = vec!["x".repeat(DEFAULT_MAX_BYTES)];
    for (facts, notice) in [
        (facts(), "[1 count-selected entries withheld for response size.]"),
        (
            ListingFacts::Find {
                max_results: 1,
                limit_reached: true,
                found_any: true,
            },
            "[1 count-selected entries withheld for response size. Result count limit 1 reached; more matches exist, total unknown.]",
        ),
        (
            ListingFacts::Ls {
                scan_count: LS_SCAN_HARD_LIMIT,
                limit_reached: true,
            },
            "[1 count-selected entries withheld for response size. Listing count limit 500 reached; more entries exist. Scan stopped after 20000 examined entries (including skips); remaining total unknown.]",
        ),
    ] {
        let mut raw = legacy(&rows, "root", facts);
        raw.meta = Some(MetaObject(serde_json::from_value(json!({
            "dev.harnx.execution_context": {"provenance": {
                "server_scope": "mcp",
                "server_identity": "harnx-fs-tools",
                "tool_name": "find",
                "call_id": "minimum",
                "worker_received_at": "2026-12-11T00:00:00.123456Z"
            }},
            "unrelated": ""
        })).unwrap()));
        // Build the oracle from literal facts, not the production formatter.
        let facts_only: Vec<ContentBlock> = serde_json::from_value(json!([{
            "type": "text", "text": notice, "annotations": {"audience": ["assistant"]}
        }])).unwrap();
        let advised: Vec<ContentBlock> = serde_json::from_value(json!([{
            "type": "text",
            "text": format!("{}. Narrow the path or pattern.]", notice.strip_suffix(".]").unwrap()),
            "annotations": {"audience": ["assistant"]}
        }])).unwrap();
        let facts_size = size(&projected(&raw, facts_only.clone()));
        assert_eq!(size(&projected(&raw, advised.clone())), facts_size + 28);
        let padding = DEFAULT_MAX_BYTES - facts_size - 28;
        // Advice fits at offset 0. Only facts fit throughout the next 28 bytes;
        // offset 29 exceeds the independently constructed facts-only minimum.
        for extra in 0..=29 {
            raw.meta.as_mut().unwrap().0.insert("unrelated".to_owned(), json!("x".repeat(padding + extra)));
            let expected = projected(&raw, facts_only.clone());
            assert_eq!(size(&expected), DEFAULT_MAX_BYTES - 28 + extra);
            let mut actual = raw.clone();
            let outcome = listing_presentation::present(presenter(&raw, &rows, facts), &mut actual);
            if extra == 29 {
                assert_eq!(outcome.unwrap_err(), listing_presentation::DELIVERY_FAILURE);
                assert_eq!(serde_json::to_value(&actual).unwrap(), serde_json::to_value(&raw).unwrap());
            } else {
                outcome.unwrap();
                let expected = if extra == 0 { projected(&raw, advised.clone()) } else { expected };
                assert_eq!(serde_json::to_value(&actual).unwrap(), serde_json::to_value(expected).unwrap());
                assert!(size(&actual) <= DEFAULT_MAX_BYTES);
                assert!(find_locations(Path::new("root"), &actual.content[0].as_text().unwrap().text).is_empty());
            }
        }
    }
}
