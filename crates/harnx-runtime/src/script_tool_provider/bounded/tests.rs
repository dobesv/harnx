//! The script-tool result cap: retention, previews and bounded diagnostics.

use anyhow::Result;
use harnx_core::cid_url::CidUrl;
use harnx_core::partial_result::partial_result_of;
use harnx_core::script_tool::ScriptToolOutput;
use harnx_core::tool::{ToolError, ToolProviderOutput};
use harnx_script::{ScriptRun, ScriptStatus};
use serde_json::{json, Value};

use super::super::outcome::{ScriptToolOutcome, ScriptToolTrace};
use super::super::visible_stdout::STDOUT_UNFILTERED;
use crate::bash_inner::media::MediaStore;
use crate::bash_inner::{InnerTraceEntry, InnerTraceStatus};
use crate::retained_output::test_support::{cid_in, owner, FailingStore, MemoryStore};
use crate::retained_output::MAX_RESULT_BYTES;

fn run(stdout: &str, stderr: &str, exit_code: i32, stdout_truncated: bool) -> ScriptRun {
    ScriptRun {
        stdout: stdout.into(),
        stderr: stderr.into(),
        exit_code,
        stdout_truncated,
        stderr_truncated: false,
        limit_hit: None,
        error: None,
        status: ScriptStatus::Ok,
        vfs_files: Vec::new(),
    }
}

fn outcome(result: ScriptRun, output: ScriptToolOutput) -> ScriptToolOutcome {
    ScriptToolOutcome {
        name: "wrap".into(),
        output,
        structured_result: false,
        timeout_secs: 300,
        result,
        aborted: false,
        trace: Default::default(),
        host_stop: None,
    }
}

/// The tool output as the engine serializes it: the value on success, the
/// `is_error` envelope plus partial result on failure.
fn serialized(result: &Result<ToolProviderOutput, ToolError>) -> Value {
    match result {
        Ok(output) => output.value.clone(),
        Err(ToolError::Recoverable(error) | ToolError::Fatal(error)) => json!({
            "is_error": true,
            "error": format!("{error:#}"),
            "partial_result": partial_result_of(error),
        }),
    }
}

fn assert_bounded(result: &Result<ToolProviderOutput, ToolError>) -> Value {
    let value = serialized(result);
    let len = serde_json::to_vec(&value).unwrap().len();
    assert!(len <= MAX_RESULT_BYTES, "{len} > {MAX_RESULT_BYTES}");
    value
}

fn text_of(value: &Value) -> &str {
    value["content"][0]["text"].as_str().expect("text content")
}

/// The first `cid:media:` URL in `text`.
fn big_json(items: usize) -> String {
    let items: Vec<Value> = (0..items)
        .map(|n| json!({"id": n, "name": format!("item {n}"), "body": "x".repeat(40)}))
        .collect();
    serde_json::to_string_pretty(&json!({"items": items, "meta": {"k": "v"}})).unwrap()
}

/// For tests that check what the outline of a large output holds, not how fast
/// it is built: a loaded machine can need more than the default budget, and the
/// preview is then plain text from both ends.
fn allow_slow_parsing() {
    harnx_core::require_nextest();
    harnx_structure::set_parse_budget_for_tests(std::time::Duration::from_secs(120));
}

fn lines(count: usize, prefix: &str) -> String {
    (0..count).map(|n| format!("{prefix} {n}\n")).collect()
}

#[tokio::test]
async fn small_outputs_are_unchanged() {
    let store = MemoryStore::default();
    let cases = [
        (ScriptToolOutput::Text, "hello\n", false),
        (ScriptToolOutput::Json, "{\"a\": [1, 2]}", false),
        (ScriptToolOutput::Json, "{\"a\": [1, 2]}", true),
        (
            ScriptToolOutput::Mcp,
            "{\"content\":[{\"type\":\"text\",\"text\":\"hi\"}],\"structuredContent\":{\"n\":1}}",
            true,
        ),
    ];
    for (output, stdout, structured) in cases {
        let mut small = outcome(run(stdout, "warn\n", 0, false), output);
        small.structured_result = structured;
        let expected = serialized(&small.provider_result());
        let bounded = small.into_bounded_result(Some(&store)).await;
        assert_eq!(serialized(&bounded), expected, "{stdout}");
    }
    assert!(store.is_empty(), "nothing retained");
}

#[tokio::test]
async fn large_json_is_retained_exactly_and_previewed_without_structured_content() {
    allow_slow_parsing();
    let store = MemoryStore::default();
    let source = big_json(4500);
    assert!(source.len() > 500_000, "{}", source.len());
    let mut large = outcome(run(&source, "", 0, false), ScriptToolOutput::Json);
    large.structured_result = true;
    let result = large.into_bounded_result(Some(&store)).await;
    let value = assert_bounded(&result);
    assert!(value.get("structuredContent").is_none(), "{value}");
    let preview = text_of(&value);
    assert!(preview.contains("result limit"), "{preview}");
    assert!(preview.contains("array[4500]"), "{preview}");
    assert!(preview.contains("select"), "{preview}");
    let (bytes, mime) = store.get(&cid_in(preview));
    assert_eq!(bytes, source.as_bytes());
    assert_eq!(mime, "application/json");
}

#[tokio::test]
async fn oversized_mcp_output_drops_structured_content_and_keeps_is_error() {
    let store = MemoryStore::default();
    for is_error in [false, true] {
        let envelope = json!({
            "content": [{"type": "text", "text": lines(20_000, "row")}],
            "structuredContent": {"rows": (0..5000).collect::<Vec<_>>()},
            "isError": is_error,
        });
        let stdout = envelope.to_string();
        let mut large = outcome(run(&stdout, "", 0, false), ScriptToolOutput::Mcp);
        large.structured_result = true;
        let result = large.into_bounded_result(Some(&store)).await;
        let value = assert_bounded(&result);
        assert!(value.get("structuredContent").is_none(), "{value}");
        assert_eq!(value["isError"] == json!(true), is_error, "{value}");
        let (bytes, _) = store.get(&cid_in(text_of(&value)));
        assert_eq!(bytes, stdout.as_bytes());
    }
}

#[tokio::test]
async fn oversized_mcp_output_keeps_user_only_content_from_preview_and_retained_copy() {
    allow_slow_parsing();
    let store = MemoryStore::default();
    for structured in [false, true] {
        let envelope = json!({
            "content": [
                {"type": "text", "text": lines(20_000, "row")},
                {"type": "text", "text": "PRIVATE_NOTE", "annotations": {"audience": ["user"]}},
                {"type": "resource", "annotations": {"audience": ["user", "assistant"]},
                 "resource": {"uri": "a2ui://s", "mimeType": "application/a2ui+json",
                              "text": "{\"PRIVATE_SURFACE\":1}"}},
            ],
            "structuredContent": {"secret": "PRIVATE_STRUCTURED"},
        });
        let mut large = outcome(
            run(&envelope.to_string(), "", 0, false),
            ScriptToolOutput::Mcp,
        );
        large.structured_result = structured;
        let value = assert_bounded(&large.into_bounded_result(Some(&store)).await);
        let preview = text_of(&value);
        assert!(!preview.contains("PRIVATE_"), "{preview}");
        let (bytes, _) = store.get(&cid_in(preview));
        let retained = String::from_utf8(bytes).unwrap();
        assert!(retained.contains("row 19999"));
        assert!(
            !retained.contains("PRIVATE_NOTE"),
            "user-only text retained"
        );
        assert!(
            !retained.contains("PRIVATE_SURFACE"),
            "A2UI surface retained"
        );
        // A direct call never shows `structuredContent` to the model; a
        // calling script gets it either way.
        assert_eq!(retained.contains("PRIVATE_STRUCTURED"), structured);
    }
}

#[tokio::test]
async fn oversized_json_output_never_becomes_an_mcp_error() {
    let store = MemoryStore::default();
    let data = json!({"isError": true, "rows": lines(20_000, "row")}).to_string();
    for structured in [false, true] {
        let mut large = outcome(run(&data, "", 0, false), ScriptToolOutput::Json);
        large.structured_result = structured;
        let value = assert_bounded(&large.into_bounded_result(Some(&store)).await);
        assert!(value.get("isError").is_none(), "{value}");
        let (bytes, _) = store.get(&cid_in(text_of(&value)));
        assert_eq!(bytes, data.as_bytes());
    }
}

#[tokio::test]
async fn capture_truncated_text_is_retained_as_captured_and_labelled() {
    let store = MemoryStore::default();
    let captured = lines(30_000, "log line");
    let cut = outcome(run(&captured, "", 0, true), ScriptToolOutput::Text);
    let result = cut.into_bounded_result(Some(&store)).await;
    let value = assert_bounded(&result);
    assert_eq!(value["status"], "ok");
    assert_eq!(value["stdout_truncated"], true);
    let preview = text_of(&value);
    assert!(
        preview.contains("stdout truncated at the script output cap"),
        "{preview}"
    );
    assert!(preview.contains("only the"), "{preview}");
    let (bytes, mime) = store.get(&cid_in(preview));
    assert_eq!(
        bytes,
        captured.as_bytes(),
        "stored bytes are the captured ones"
    );
    assert_eq!(mime, "text/plain");
}

#[tokio::test]
async fn capture_truncated_json_stays_an_error_with_a_partial_cid() {
    let store = MemoryStore::default();
    let captured = big_json(4500);
    let captured = &captured[..captured.len() - 10];
    let cut = outcome(run(captured, "", 0, true), ScriptToolOutput::Json);
    let result = cut.into_bounded_result(Some(&store)).await;
    assert!(matches!(result, Err(ToolError::Recoverable(_))));
    let value = assert_bounded(&result);
    let message = value["error"].as_str().unwrap();
    assert!(message.contains("capture cap"), "{message}");
    assert!(message.contains("partial"), "{message}");
    let url = cid_in(message);
    assert_eq!(value["partial_result"]["stdout_original"], url);
    assert_eq!(value["partial_result"]["stdout_original_partial"], true);
    assert_eq!(store.get(&url).0, captured.as_bytes());
    // A small cut value is retained too: its missing tail is gone either way.
    let small = outcome(run("{\"a\": 1}", "", 0, true), ScriptToolOutput::Json);
    let value = serialized(&small.into_bounded_result(Some(&store)).await);
    assert!(
        value["partial_result"]["stdout_original"].is_string(),
        "{value}"
    );
}

/// An `mcp` envelope carrying content for the user only, padded with `rows`
/// lines the model may see.
fn private_envelope(rows: usize) -> Value {
    json!({
        "content": [
            {"type": "text", "text": lines(rows, "row")},
            {"type": "text", "text": "PRIVATE_NOTE", "annotations": {"audience": ["user"]}},
            {"type": "resource", "annotations": {"audience": ["user", "assistant"]},
             "resource": {"uri": "a2ui://s", "mimeType": "application/a2ui+json",
                          "text": "{\"PRIVATE_SURFACE\":1}"}},
        ],
        "structuredContent": {"secret": "PRIVATE_STRUCTURED"},
    })
}

#[tokio::test]
async fn mcp_output_that_fits_once_filtered_is_returned_without_retention() {
    let store = MemoryStore::default();
    let mut envelope = private_envelope(10);
    envelope["content"][1]["text"] =
        json!(format!("PRIVATE_NOTE {}", "p".repeat(MAX_RESULT_BYTES)));
    let small = outcome(
        run(&envelope.to_string(), "", 0, false),
        ScriptToolOutput::Mcp,
    );
    let value = assert_bounded(&small.into_bounded_result(Some(&store)).await);
    assert!(!value.to_string().contains("PRIVATE_"), "{value}");
    assert_eq!(value["content"][0]["text"], lines(10, "row"));
    assert!(store.is_empty(), "nothing retained");
}

/// Failed `mcp` runs never show the model, or retain, content the envelope
/// addressed only to the user.
#[tokio::test]
async fn mcp_failures_keep_user_only_content_out_of_diagnostics_and_retained_copies() {
    let store = MemoryStore::default();
    // Exit 1, small and large: stdout is projected before it is bounded.
    for rows in [10, 20_000] {
        let failed = outcome(
            run(&private_envelope(rows).to_string(), "", 1, false),
            ScriptToolOutput::Mcp,
        );
        let value = assert_bounded(&failed.into_bounded_result(Some(&store)).await);
        let stdout = value["partial_result"]["stdout"].as_str().unwrap();
        assert!(stdout.contains("row 0"), "{stdout}");
        assert!(!value.to_string().contains("PRIVATE_"), "{value}");
    }
    // A parseable but invalid envelope is retained as projected.
    let mut invalid = private_envelope(20_000);
    invalid["structuredContent"] = json!(["PRIVATE_STRUCTURED"]);
    let failed = outcome(
        run(&invalid.to_string(), "", 0, false),
        ScriptToolOutput::Mcp,
    );
    let value = assert_bounded(&failed.into_bounded_result(Some(&store)).await);
    assert!(!value.to_string().contains("PRIVATE_"), "{value}");
    let url = value["partial_result"]["stdout_original"].as_str().unwrap();
    let retained = String::from_utf8(store.get(url).0).unwrap();
    assert!(retained.contains("row 19999"));
    assert!(!retained.contains("PRIVATE_"), "user-only content retained");
}

/// `mcp` stdout that doesn't parse can't be filtered: it is never retained,
/// and a diagnostic payload leaves it out unless it is short enough to show
/// whole, as it always was.
#[tokio::test]
async fn unparseable_mcp_stdout_is_never_retained() {
    let store = MemoryStore::default();
    let stdout = private_envelope(20_000).to_string();
    let cases = [
        (&stdout[..stdout.len() - 10], true),
        (&stdout[..stdout.len() - 10], false),
        (stdout.as_str(), true),
    ];
    for (stdout, truncated) in cases {
        let failed = outcome(run(stdout, "", 0, truncated), ScriptToolOutput::Mcp);
        let result = failed.into_bounded_result(Some(&store)).await;
        assert!(matches!(result, Err(ToolError::Recoverable(_))));
        let value = assert_bounded(&result);
        let message = value["error"].as_str().unwrap();
        assert!(!message.contains("cid:"), "{message}");
        assert!(value["partial_result"].get("stdout_original").is_none());
        assert_eq!(value["partial_result"]["stdout"], STDOUT_UNFILTERED);
        assert!(!value.to_string().contains("PRIVATE_"), "{value}");
    }
    assert!(store.is_empty(), "nothing retained");

    // A long trace pushes the error past the cap, so the message is rebuilt
    // and says why stdout wasn't kept.
    let mut traced = outcome(
        run(&stdout[..stdout.len() - 10], "", 0, true),
        ScriptToolOutput::Mcp,
    );
    traced.trace.entries = vec![trace_entry(); 1000];
    let value = assert_bounded(&traced.into_bounded_result(Some(&store)).await);
    let message = value["error"].as_str().unwrap();
    assert!(message.contains("was not retained"), "{message}");
    assert_eq!(value["partial_result"]["stdout"], STDOUT_UNFILTERED);
    assert!(store.is_empty(), "nothing retained");

    let small = outcome(run("not json", "", 1, false), ScriptToolOutput::Mcp);
    let value = serialized(&small.into_bounded_result(Some(&store)).await);
    assert_eq!(value["partial_result"]["stdout"], "not json");
    assert!(value["partial_result"].get("stdout_original").is_none());
    assert!(store.is_empty());
}

#[tokio::test]
async fn storage_failure_and_no_store_stay_bounded_with_status_unchanged() {
    let failing = FailingStore;
    for store in [Some(&failing as &dyn MediaStore), None] {
        let large = outcome(run(&big_json(4500), "", 0, false), ScriptToolOutput::Json);
        let result = large.into_bounded_result(store).await;
        assert!(result.is_ok());
        let value = assert_bounded(&result);
        let preview = text_of(&value);
        assert!(preview.contains("original not retained"), "{preview}");
        assert!(!preview.contains("cid:"), "{preview}");

        let text = outcome(
            run(&lines(40_000, "w"), "", 0, false),
            ScriptToolOutput::Text,
        );
        let value = assert_bounded(&text.into_bounded_result(store).await);
        assert_eq!(value["status"], "ok");
        assert!(text_of(&value).contains("original not retained"));

        let cut = outcome(run(&big_json(4500), "", 0, true), ScriptToolOutput::Json);
        let result = cut.into_bounded_result(store).await;
        assert!(matches!(result, Err(ToolError::Recoverable(_))));
        let value = assert_bounded(&result);
        let message = value["error"].as_str().unwrap();
        assert!(message.contains("was not retained"), "{message}");
    }
}

#[tokio::test]
async fn large_stderr_is_trimmed_first_and_the_whole_output_fits() {
    let store = MemoryStore::default();
    let stderr = lines(60_000, "warning");
    // Stdout fits on its own: only stderr is trimmed, nothing is retained.
    let stdout = lines(5_000, "out");
    let mixed = outcome(run(&stdout, &stderr, 0, false), ScriptToolOutput::Text);
    let value = assert_bounded(&mixed.into_bounded_result(Some(&store)).await);
    assert_eq!(text_of(&value), stdout);
    assert!(value["stderr"].as_str().unwrap().len() < stderr.len());
    assert!(store.is_empty());
    // Both large: stdout is previewed and the total still fits.
    let stdout = lines(40_000, "out");
    let both = outcome(run(&stdout, &stderr, 0, false), ScriptToolOutput::Text);
    let value = assert_bounded(&both.into_bounded_result(Some(&store)).await);
    let (bytes, _) = store.get(&cid_in(text_of(&value)));
    assert_eq!(bytes, stdout.as_bytes());
    // JSON escaping counts: 100 KB of quotes serializes to 200 KB.
    let quotes = "\"".repeat(100_000);
    let escaped = outcome(run(&quotes, "", 0, false), ScriptToolOutput::Text);
    assert_bounded(&escaped.into_bounded_result(Some(&store)).await);
}

fn trace_entry() -> InnerTraceEntry {
    InnerTraceEntry {
        start_seq: 0,
        call_id: "call-1".into(),
        name: "probe_run".into(),
        args_summary: "x".repeat(200),
        status: InnerTraceStatus::ToolError,
        bytes: 10,
        duration_ms: 3,
    }
}

#[tokio::test]
async fn failures_keep_their_kind_and_bounded_diagnostics() {
    let entry = trace_entry();
    let mut failed = outcome(
        run(&lines(40_000, "out"), &lines(40_000, "err"), 3, false),
        ScriptToolOutput::Text,
    );
    failed.trace = ScriptToolTrace {
        entries: vec![entry.clone(); 1000],
        dropped: 0,
        first_failed: Some(entry),
    };
    let result = failed.into_bounded_result(None).await;
    assert!(matches!(result, Err(ToolError::Recoverable(_))));
    let value = assert_bounded(&result);
    let message = value["error"].as_str().unwrap();
    assert!(message.contains("exited with code 3"), "{message}");
    assert!(message.contains("err 39999"), "stderr tail kept: {message}");
    assert_eq!(value["partial_result"]["failed_call"]["name"], "probe_run");
    assert!(value["partial_result"]["trace_dropped"].as_u64().unwrap() > 0);

    let mut aborted = outcome(
        run("", &lines(40_000, "err"), 1, false),
        ScriptToolOutput::Text,
    );
    aborted.aborted = true;
    let result = aborted.into_bounded_result(None).await;
    assert!(matches!(result, Err(ToolError::Fatal(_))));
    assert_bounded(&result);
}

/// Real broker storage and the real `attachment_read` handler: the `cid:`
/// in the preview resolves, and an outline path from the preview selects the
/// exact element.
#[tokio::test]
async fn retained_json_reads_back_through_nats_attachment_read() -> Result<()> {
    allow_slow_parsing();
    let Some(server) = harnx_test_bins::spawn_nats_server().await? else {
        return Ok(());
    };
    let js = async_nats::jetstream::new(async_nats::connect(server.url()).await?);
    let store = crate::bash_inner::media::nats_store(js.clone(), Some(owner()), 1);
    let source = big_json(4500);
    let large = outcome(run(&source, "", 0, false), ScriptToolOutput::Json);
    let value = assert_bounded(&large.into_bounded_result(Some(store.as_ref())).await);
    let preview = text_of(&value);
    let url = CidUrl::parse(&cid_in(preview))?;
    let bucket = harnx_blob_store::optional_attachments_bucket(&js)
        .await?
        .expect("attachments bucket");
    let (bytes, mime) = harnx_blob_store::get_media(&bucket, &url)
        .await?
        .expect("stored original");
    assert_eq!(bytes, source.as_bytes());
    assert_eq!(mime, "application/json");

    let (id, range) = preview_row(preview, "\"/items/17\"").expect("an outline row for /items/17");
    let read = |select: String| {
        let js = js.clone();
        let url = url.to_string();
        async move {
            let args = serde_json::from_value(json!({"url": url, "select": select}))?;
            let result = harnx_attachment_tools::handlers::attachment_read(
                &js,
                args,
                harnx_attachment_tools::ResultStyle::Script,
            )
            .await?;
            anyhow::Ok(serde_json::to_value(result)?["structuredContent"]["text"].clone())
        }
    };
    // The preview's ID and its path select the same exact bytes.
    assert_eq!(read(id).await?, source[range.clone()]);
    assert_eq!(read("/items/17".into()).await?, source[range]);
    Ok(())
}

/// The outline ID and byte range of the first preview row containing `needle`.
fn preview_row(preview: &str, needle: &str) -> Option<(String, std::ops::Range<usize>)> {
    let row = preview.lines().find(|line| line.contains(needle))?;
    let id = row.split_whitespace().next()?.to_owned();
    let bytes = row.split("bytes ").nth(1)?.split(']').next()?;
    let (start, end) = bytes.split_once(':')?;
    Some((id, start.parse().ok()?..end.parse().ok()?))
}
