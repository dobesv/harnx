//! The rendered report parsed back the way `script_usage` reads it, and
//! the front matter that sits above the stream blocks.

use super::*;

/// Counts and byte totals per `(name, status)` from the operator payload's
/// raw trace, the ground truth the rendered report is parsed back against.
fn trace_totals(payload: &Value) -> Vec<(String, String, u64, u64)> {
    let mut totals: Vec<(String, String, u64, u64)> = Vec::new();
    for entry in payload["trace"].as_array().unwrap() {
        let name = entry["name"].as_str().unwrap();
        let status = entry["status"].as_str().unwrap();
        let bytes = entry["bytes"].as_u64().unwrap();
        match totals.iter_mut().find(|t| t.0 == name && t.1 == status) {
            Some(t) => {
                t.2 += 1;
                t.3 += bytes;
            }
            None => totals.push((name.into(), status.into(), 1, bytes)),
        }
    }
    totals.sort();
    totals
}

fn parsed_totals(payload: &Value) -> Vec<(String, String, u64, u64)> {
    let text = payload["content"][0]["text"].as_str().unwrap();
    let parsed = crate::script_usage::parse_report(text);
    assert_eq!(parsed.unparsed_lines, 0, "{text}");
    let mut totals: Vec<(String, String, u64, u64)> = Vec::new();
    for r in &parsed.rows {
        match totals.iter_mut().find(|t| t.0 == r.name && t.1 == r.status) {
            Some(t) => {
                t.2 += r.count;
                t.3 += r.bytes;
            }
            None => totals.push((r.name.clone(), r.status.clone(), r.count, r.bytes)),
        }
    }
    totals.sort();
    totals
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn script_usage_parser_reads_the_per_call_report() {
    let (bash, _slot, _ctx) = harness(FakeProvider::new(), Vec::new());
    let abort = create_abort_signal();
    let script =
        "set +e\nfs_read --path a >/dev/null\nfs_read --path b >/dev/null\nbroken --path x\nfs_read --path c >/dev/null\n";
    let payload = ok(run(&bash, script, &abort).await).value;
    let expected = trace_totals(&payload);
    assert_eq!(expected.iter().map(|t| t.2).sum::<u64>(), 4);
    assert!(expected.iter().any(|t| t.1 == "tool_error"), "{expected:?}");
    assert_eq!(parsed_totals(&payload), expected);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn script_usage_parser_reads_the_grouped_report() {
    let (bash, _slot, _ctx) = harness(FakeProvider::new(), Vec::new());
    let abort = create_abort_signal();
    let script = format!(
        "set +e\n{}{}{}",
        "fs_read --path a >/dev/null\n".repeat(8),
        "broken --path x\n".repeat(3),
        "fs_read --path a >/dev/null\n"
    );
    let payload = ok(run(&bash, &script, &abort).await).value;
    let expected = trace_totals(&payload);
    assert_eq!(expected.iter().map(|t| t.2).sum::<u64>(), 12);
    assert_eq!(parsed_totals(&payload), expected);
}

/// YAML front matter of a rendered report: the text between the opening
/// fence and the first line that closes it.
fn report_header(text: &str) -> serde_yaml::Value {
    let body = text.strip_prefix("```yaml\n").expect(text);
    let end = body.find("\n```\n").expect(text);
    serde_yaml::from_str(&body[..end]).expect(text)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn report_lists_files_left_in_the_virtual_filesystem() {
    let (bash, _slot, _ctx) = harness(FakeProvider::new(), Vec::new());
    let abort = create_abort_signal();
    let script = concat!(
        "fs_read --path a >/dev/null\n",
        "echo x > '/tmp/0\"quote'\n",
        "echo x > '/tmp/1 ``` #: [x], |'\n",
        "mkdir -p /tmp/d\n",
        "for n in 2 3 4 5 6 7; do echo x > /tmp/d/f$n; done\n",
        "echo done\n",
    );
    let payload = ok(run(&bash, script, &abort).await).value;
    let text = payload["content"][0]["text"].as_str().unwrap();

    // The awkward name mixes a quote, a fence and YAML flow/comment
    // characters. BashKit refuses line breaks in paths, and on Windows its
    // `normalize_path` splits on `\` (host `Path::components`), so neither
    // can appear in a portable VFS filename; the unit tests in
    // `discarded_files` cover escaping both.
    let header = report_header(text);
    let listed: Vec<String> =
        serde_yaml::from_value(header["discarded_files"].clone()).expect(text);
    assert_eq!(
        listed,
        [
            "/tmp/0\"quote",
            "/tmp/1 ``` #: [x], |",
            "/tmp/d/f2",
            "/tmp/d/f3",
            "/tmp/d/f4",
        ],
        "{text}"
    );
    assert_eq!(header["discarded_files_omitted"], 3, "{text}");
    assert!(
        text.lines()
            .any(|l| l.starts_with("discarded_files: [") && l.ends_with(']')),
        "paths must render on one line: {text}"
    );
    // The awkward name must not close the front-matter fence early: the
    // stdout block still follows the header intact.
    assert!(
        text.contains("```\n<!-- start stdout -->\n```\ndone\n"),
        "{text}"
    );
    // The new header does not disturb trace parsing.
    assert_eq!(parsed_totals(&payload), trace_totals(&payload));
    assert_eq!(trace_totals(&payload).iter().map(|t| t.2).sum::<u64>(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn report_omits_discarded_files_when_none_are_left() {
    let (bash, _slot, _ctx) = harness(FakeProvider::new(), Vec::new());
    let abort = create_abort_signal();
    let payload = ok(run(&bash, "echo hi > /tmp/x; rm /tmp/x; echo ok", &abort).await).value;
    let text = payload["content"][0]["text"].as_str().unwrap();
    assert!(!text.contains("discarded_files"), "{text}");
}
