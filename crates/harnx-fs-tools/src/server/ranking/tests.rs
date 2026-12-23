use super::*;

fn search(pattern: &str, files: &[(&str, &str)], limit: usize) -> Selection {
    let query = Query::new(pattern, true).unwrap();
    let docs = files
        .iter()
        .map(|(path, content)| query.scan(Path::new(path), content.as_bytes()));
    select(docs.collect(), limit)
}

fn paths(selection: &Selection) -> Vec<&str> {
    selection
        .hits
        .iter()
        .map(|hit| hit.path.to_str().unwrap())
        .collect()
}

#[test]
fn validates_bytes_and_distinct_terms_after_case_handling() {
    assert!(Query::new(" \t\n\u{2003}", true).is_err());
    let pattern = "a b c d e f g h i j k l A";
    assert!(Query::new(pattern, true).is_ok());
    assert!(Query::new(pattern, false).is_err());
    assert!(Query::new("a b c d e f g h i j k l m", true).is_err());
    assert!(Query::new(&"ä".repeat(512), true).is_ok());
    assert!(Query::new(&"ä".repeat(513), true).is_err());
}

#[test]
fn substring_terms_are_literal_and_can_overlap() {
    let result = search(
        "move\tMOVE cycle cycles [",
        &[
            ("a.rs", "move\nassertNoFolderMoveCycles[0]"),
            ("move.rs", "other"),
            ("b.rs", "move[\ncycle"),
        ],
        10,
    );
    assert_eq!(paths(&result), ["a.rs", "b.rs"]);
    assert_eq!(result.hits[0].line, 2);
    assert_eq!(result.total, 2);
    let literal = search("a.*b", &[("c", "axxb"), ("d", "a.*b")], 2);
    assert_eq!(paths(&literal), ["d"]);
}

#[test]
fn unicode_case_and_invalid_utf8_preserve_line_numbers_and_original_fingerprint() {
    let path = Path::new("file");
    let bytes = b"\xff\r\n\r\n\xc3\x89COLE\n";
    let query = Query::new("école", true).unwrap();
    let doc = query.scan(path, bytes);
    assert_eq!(doc.line(), Some(3));
    let result = select(vec![doc], 1);
    assert_eq!(result.hits[0].fingerprint, fingerprint(bytes));
    assert_ne!(
        result.hits[0].fingerprint,
        fingerprint("�\r\n\r\nÉCOLE\n".as_bytes())
    );
    for (term, expected) in [
        ("�", Some(1)),
        ("école", None),
        ("cole", None),
        ("COLE", Some(3)),
    ] {
        let exact = Query::new(term, false).unwrap();
        assert_eq!(exact.scan(path, bytes).line(), expected);
    }
}

#[test]
fn long_excerpts_show_the_match_in_original_text_even_when_lowercase_expands() {
    let query = Query::new("école", true).unwrap();
    for prefix in ["a".repeat(800), "İ".repeat(800), "K".repeat(800)] {
        let line = format!("{prefix}ÉCOLE{}", "ß".repeat(500));
        let excerpt = query.excerpt(&line);
        assert!(excerpt.starts_with("...") && excerpt.ends_with("..."));
        assert!(excerpt.contains("ÉCOLE"));
        assert!(excerpt.len() <= GREP_MAX_LINE_LENGTH + 3);
    }
    let ascii = Query::new("needle", true).unwrap();
    assert_eq!(ascii.excerpt("needle"), "needle");
    assert!(ascii
        .excerpt(&format!("{}NEEDLE", "x".repeat(800)))
        .ends_with("NEEDLE"));
}

#[test]
fn representative_favors_coverage_then_non_import_then_earliest() {
    let result = search(
        "move cycle",
        &[
            (
                "a.rs",
                "use a::MoveCycle;\n\nfn move_cycle() {}\nmove cycle",
            ),
            ("b.ts", "import { MoveCycle } from 'lib';\nmove"),
            ("c", "move move move\ncycle move\nmove cycle"),
        ],
        3,
    );
    assert_eq!(result.hits.len(), 3);
    for hit in result.hits {
        let expected = match hit.path.to_str().unwrap() {
            "a.rs" => 3,
            "b.ts" => 1,
            "c" => 2,
            _ => unreachable!(),
        };
        assert_eq!(hit.line, expected);
    }
}

#[test]
fn equally_relevant_function_declarations_win_over_types_and_imports_in_source() {
    let query = Query::new("activity report", true).unwrap();
    let code = b"import { ActivityReport } from 'types';\n\
        export interface ActivityReportOptions {}\n\
        type ActivityReportArgs = {};\n\
        export default async function generateActivityReport(\n\
        function otherActivityReport() {}";
    assert_eq!(query.scan(Path::new("file.ts"), code).line(), Some(4));
    let alias = b"type ActivityReportArgs = {};\nexport default function generateActivityReport(";
    assert_eq!(query.scan(Path::new("file.ts"), alias).line(), Some(2));
    let weaker = b"type ActivityReportArgs = {};\nfunction report() {}";
    assert_eq!(query.scan(Path::new("file.ts"), weaker).line(), Some(1));
}

#[test]
fn code_examples_do_not_displace_equally_relevant_prose() {
    let query = Query::new("activity report", true).unwrap();
    let contents = b"Use the activity report\nfunction generateActivityReport() {}";
    for file in ["guide.md", "notes.txt", "README"] {
        assert_eq!(query.scan(Path::new(file), contents).line(), Some(1));
    }
}

#[test]
fn classifies_test_suffixes_without_treating_similar_filenames_as_tests() {
    for file in [
        "a.unitTest.ts",
        "b.intTest.ts",
        "c.e2eTest.ts",
        "d_tests.rs",
    ] {
        assert_eq!(group(Path::new(file)), "tests", "{file}");
    }
    for file in ["contest.ts", "latest.rs", "testimony.ts"] {
        assert_eq!(group(Path::new(file)), "code", "{file}");
    }
}

#[test]
fn late_hits_win_by_coverage_colocation_and_stem_before_limiting() {
    let files = [
        ("a.rs", "alpha alpha"),
        ("b.rs", "alpha\nbravo"),
        ("c.rs", "alpha bravo"),
        ("AlphaBravo.rs", "alpha bravo"),
    ];
    assert_eq!(paths(&search("alpha bravo", &files, 1)), ["AlphaBravo.rs"]);
    assert_eq!(
        paths(&search("alpha bravo", &files, usize::MAX)),
        ["AlphaBravo.rs", "c.rs", "b.rs", "a.rs"]
    );
    let hidden = search("alpha bravo", &files, 0);
    assert!(hidden.hits.is_empty());
    assert_eq!(hidden.total, 4);
    assert_eq!(search("zzz", &files, 1).total, 0);
    assert_eq!(select(Vec::new(), 1).total, 0);
}

#[test]
fn document_frequency_includes_nonmatching_files() {
    let mut files = vec![
        ("a", "alpha alpha"),
        ("b", "bravo -----"),
        ("c", "alpha -----"),
    ];
    assert_eq!(paths(&search("alpha bravo", &files, 1)), ["b"]);
    // As both terms become rare, the difference in term frequency wins.
    files.extend([("other", "other -----"); 16]);
    assert_eq!(paths(&search("alpha bravo", &files, 1)), ["a"]);
}

#[test]
fn score_ties_resolve_by_path_regardless_of_traversal_order() {
    let mut files = [("z", "hit"), ("a", "hit"), ("m", "hit")];
    for _ in 0..2 {
        assert_eq!(paths(&search("hit", &files, 2)), ["a", "m"]);
        files.reverse();
    }
}

#[test]
fn group_reservations_cover_small_and_large_limits() {
    let files = [
        ("a", "hit"),
        ("b", "hit"),
        ("c", "hit"),
        ("d", "hit"),
        ("e", "hit"),
        ("f.MD", "hit"),
        ("tests/g", "hit"),
        ("z.spec.ts", "hit"),
    ];
    assert_eq!(paths(&search("hit", &files, 2)), ["a", "f.MD"]);
    assert_eq!(
        paths(&search("hit", &files, 4)),
        ["a", "f.MD", "tests/g", "b"]
    );
    let result = search("hit", &files, 6);
    assert_eq!(paths(&result), ["a", "b", "c", "f.MD", "tests/g", "d"]);
    assert_eq!(result.hits[3].group, "docs");
    assert_eq!(result.hits[4].group, "tests");
}

#[test]
fn small_limit_starts_with_best_group_and_unused_slots_fill_by_score() {
    let files = [
        ("a.spec.ts", "hit"),
        ("b_test.go", "hit"),
        ("c", "hit"),
        ("d", "hit"),
        ("e", "hit"),
        ("f", "hit"),
    ];
    assert_eq!(paths(&search("hit", &files, 2)), ["a.spec.ts", "c"]);
    assert_eq!(
        paths(&search("hit", &files, 5)),
        ["a.spec.ts", "b_test.go", "c", "d", "e"]
    );
}
