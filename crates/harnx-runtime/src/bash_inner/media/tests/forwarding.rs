//! A successful `bash` run shows the model the inner-call images whose marker
//! lines reach its final stdout (#3200).

use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

/// A second, different inline image.
const OTHER: &str = "AP8B";

pub(crate) fn data_url(mime: &str, bytes: &[u8]) -> String {
    format!(
        "data:{mime};base64,{}",
        harnx_core::crypto::base64_encode(bytes)
    )
}

/// The CID hydration accepts for these bytes under the test session.
pub(crate) fn canonical_cid(mime: &str, bytes: &[u8]) -> String {
    cid_for_data_url_with_session(&owner(), &data_url(mime, bytes))
}

fn stored_cid(data: &str) -> String {
    cid_for_data_url_with_session(&owner(), &format!("data:image/png;base64,{data}"))
}

/// Media storage that keeps each blob's MIME type, counts fetches and can
/// hold fetches until released.
#[derive(Default)]
pub(crate) struct TypedStore {
    blobs: Mutex<HashMap<String, (String, Vec<u8>)>>,
    pub(crate) fetches: AtomicUsize,
    gate: Option<(
        tokio::sync::mpsc::UnboundedSender<()>,
        tokio::sync::Semaphore,
    )>,
}

impl TypedStore {
    pub(crate) fn gated() -> (Arc<Self>, tokio::sync::mpsc::UnboundedReceiver<()>) {
        let (started, rx) = tokio::sync::mpsc::unbounded_channel();
        let store = Self {
            gate: Some((started, tokio::sync::Semaphore::new(0))),
            ..Self::default()
        };
        (Arc::new(store), rx)
    }

    /// Put a blob under any CID, as an upstream tool might.
    pub(crate) fn put(&self, cid: &str, mime: &str, bytes: Vec<u8>) {
        self.blobs
            .lock()
            .unwrap()
            .insert(cid.into(), (mime.into(), bytes));
    }

    /// Put a blob under its canonical CID and return the CID.
    pub(crate) fn put_canonical(&self, mime: &str, bytes: Vec<u8>) -> String {
        let cid = canonical_cid(mime, &bytes);
        self.put(&cid, mime, bytes);
        cid
    }

    /// The blob is present and its CID is the digest hydration checks.
    #[track_caller]
    pub(crate) fn assert_hydrates(&self, cid: &str) {
        let blobs = self.blobs.lock().unwrap();
        let (mime, bytes) = blobs.get(cid).expect("forwarded blob is stored");
        assert_eq!(cid, canonical_cid(mime, bytes), "digest mismatch");
    }

    pub(crate) fn fetch_count(&self) -> usize {
        self.fetches.load(Ordering::SeqCst)
    }

    pub(crate) fn blob_count(&self) -> usize {
        self.blobs.lock().unwrap().len()
    }
}

#[async_trait::async_trait]
impl MediaStore for TypedStore {
    async fn store(&self, data_url: &str) -> Result<ExternalizedAttachment> {
        let (mime_type, bytes) = crate::nats_attachments::parse_data_url(data_url)?;
        let cid = cid_for_data_url_with_session(&owner(), data_url);
        let size = bytes.len();
        self.put(&cid, &mime_type, bytes);
        Ok(ExternalizedAttachment {
            cid,
            mime_type,
            size,
        })
    }
}

#[async_trait::async_trait]
impl AttachmentFetcher for TypedStore {
    async fn fetch(&self, cid: &str, max_bytes: u64) -> io::Result<Vec<u8>> {
        Ok(self.fetch_with_type(cid, max_bytes).await?.0)
    }

    async fn size(&self, cid: &str) -> io::Result<Option<u64>> {
        Ok(self
            .blobs
            .lock()
            .unwrap()
            .get(cid)
            .map(|(_, bytes)| bytes.len() as u64))
    }

    async fn fetch_with_type(
        &self,
        cid: &str,
        max_bytes: u64,
    ) -> io::Result<(Vec<u8>, Option<String>)> {
        self.fetches.fetch_add(1, Ordering::SeqCst);
        if let Some((started, release)) = &self.gate {
            let _ = started.send(());
            release.acquire().await.map_err(io::Error::other)?.forget();
        }
        let (mime, bytes) = self
            .blobs
            .lock()
            .unwrap()
            .get(cid)
            .cloned()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "attachment missing"))?;
        if bytes.len() as u64 > max_bytes {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "too large"));
        }
        Ok((bytes, Some(mime)))
    }
}

fn link_block(cid: &str, mime: &str) -> Value {
    json!({"type":"resource_link", "uri":cid, "mimeType":mime, "size":68})
}

fn typed_harness(
    value: Value,
    sequence: Vec<Value>,
    store: &Arc<TypedStore>,
    fetcher: bool,
) -> (BashProvider, Arc<ToolEvalContext>) {
    harness_with_post_hook(
        value,
        HarnessOptions {
            store: Some(store.clone()),
            fetcher: fetcher.then(|| store.clone() as Arc<dyn AttachmentFetcher>),
            fail: false,
            mutation: None,
            sequence,
            operator: false,
        },
    )
}

async fn call(provider: &BashProvider, arguments: Value) -> Result<ToolProviderOutput, ToolError> {
    provider
        .call_tool("bash", arguments, &create_abort_signal())
        .await
}

/// The successful result's content blocks after the report.
#[track_caller]
fn links(result: &Value) -> Vec<Value> {
    result["content"].as_array().unwrap()[1..].to_vec()
}

fn image_link(cid: &str) -> Value {
    json!({"type":"resource_link", "uri":cid, "mimeType":"image/png"})
}

fn report(result: &Value) -> &str {
    result["content"][0]["text"].as_str().unwrap()
}

#[tokio::test]
async fn distinct_stdout_markers_forward_once_each_in_first_occurrence_order() {
    let store = Arc::new(TypedStore::default());
    let (provider, _ctx) = typed_harness(
        json!({"content":[image()]}),
        vec![json!({"content":[image_data(OTHER)]})],
        &store,
        true,
    );
    let result = run(&provider, "screenshot\nscreenshot\nscreenshot -o text").await;
    assert_exit_code(&result, 0);
    assert_eq!(
        report(&result).matches("[attachment: cid:media:").count(),
        3
    );
    assert_eq!(
        links(&result),
        [image_link(&stored_cid(OTHER)), image_link(&stored_cid(PNG))],
        "{result}"
    );
    assert!(!report(&result).contains("not shown to the model"));
    assert_eq!(store.fetch_count(), 0, "stored images need no fetch");
}

fn image_data(data: &str) -> Value {
    json!({"type":"image", "mimeType":"image/png", "data":data})
}

#[tokio::test]
async fn redirected_captured_json_stderr_and_prose_markers_forward_nothing() {
    for script in [
        "screenshot > /dev/null",
        "x=$(screenshot); echo \"${#x}\"",
        "screenshot -o json",
        "screenshot >&2",
        "echo \"see $(screenshot)\"",
        "screenshot | sed 's/^/  /'",
    ] {
        let store = Arc::new(TypedStore::default());
        let (provider, _ctx) = typed_harness(json!({"content":[image()]}), vec![], &store, true);
        let result = run(&provider, script).await;
        assert_exit_code(&result, 0);
        assert_eq!(
            result["content"].as_array().unwrap().len(),
            1,
            "{script}: {result}"
        );
        let registered = provider
            .last_run
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .image_candidates();
        assert_eq!(registered.len(), 1, "{script}: the image was a candidate");
    }
}

#[tokio::test]
async fn python_printing_the_tool_result_forwards_its_image() {
    let store = Arc::new(TypedStore::default());
    let (provider, _ctx) = typed_harness(json!({"content":[image()]}), vec![], &store, true);
    let result = run(
        &provider,
        "python3 - <<'EOF'\nprint(tools.screenshot())\nEOF",
    )
    .await;
    assert_exit_code(&result, 0);
    assert_eq!(links(&result), [image_link(&stored_cid(PNG))], "{result}");
}

#[tokio::test]
async fn pass_through_links_are_re_stored_under_a_cid_that_hydrates() {
    let store = Arc::new(TypedStore::default());
    let canonical = store.put_canonical("image/png", b"canonical".to_vec());
    // A raw-bytes or foreign-session CID: valid syntax, wrong digest.
    let raw = format!(
        "cid:media:pantheon%2Fatlas/inner1/{}",
        harnx_core::crypto::sha256("raw bytes")
    );
    store.put(&raw, "image/jpeg", b"raw".to_vec());
    let (provider, _ctx) = typed_harness(
        json!({"content":[]}),
        vec![
            json!({"content":[link_block(&canonical, "image/png")]}),
            json!({"content":[link_block(&raw, "image/png")]}),
        ],
        &store,
        true,
    );
    let result = run(&provider, "screenshot; screenshot").await;
    assert_exit_code(&result, 0);
    let forwarded = links(&result);
    assert_eq!(forwarded.len(), 2, "{result}");
    assert_eq!(forwarded[0], image_link(&canonical));
    let restored = forwarded[1]["uri"].as_str().unwrap();
    assert_ne!(restored, raw);
    // The blob's recorded type wins over the link's claim.
    assert_eq!(forwarded[1]["mimeType"], "image/jpeg");
    assert_eq!(restored, canonical_cid("image/jpeg", b"raw"));
    for link in &forwarded {
        store.assert_hydrates(link["uri"].as_str().unwrap());
    }
    assert_eq!(store.fetch_count(), 2);
}

#[tokio::test]
async fn missing_non_image_and_oversized_links_are_dropped_with_a_note() {
    let store = Arc::new(TypedStore::default());
    let missing = canonical_cid("image/png", b"never stored");
    let pdf = store.put_canonical("application/pdf", b"%PDF".to_vec());
    let big = store.put_canonical("image/png", vec![0; 5 * 1024 * 1024 + 1]);
    let (provider, _ctx) = typed_harness(
        json!({"content":[image()]}),
        vec![
            json!({"content":[link_block(&missing, "image/png")]}),
            json!({"content":[link_block(&pdf, "image/png")]}),
            // Claims 68 bytes; the blob is over 5 MiB.
            json!({"content":[link_block(&big, "image/png")]}),
        ],
        &store,
        true,
    );
    let result = run(&provider, "screenshot; screenshot; screenshot; screenshot").await;
    assert_exit_code(&result, 0);
    assert_eq!(links(&result), [image_link(&stored_cid(PNG))], "{result}");
    assert!(
        report(&result).contains("[3 image(s) not shown to the model: missing, not an image"),
        "{result}"
    );
}

#[tokio::test]
async fn without_a_fetcher_stored_images_forward_and_links_are_dropped() {
    let store = Arc::new(TypedStore::default());
    let canonical = store.put_canonical("image/png", b"canonical".to_vec());
    let (provider, _ctx) = typed_harness(
        json!({"content":[image()]}),
        vec![json!({"content":[link_block(&canonical, "image/png")]})],
        &store,
        false,
    );
    let result = run(&provider, "screenshot; screenshot").await;
    assert_exit_code(&result, 0);
    assert_eq!(links(&result), [image_link(&stored_cid(PNG))], "{result}");
    assert!(report(&result).contains("[1 image(s) not shown to the model"));
    assert_eq!(store.fetch_count(), 0);

    // No store either: the link-only run still succeeds, without the image.
    let (provider, _ctx) = model_harness(
        json!({"content":[link_block(&canonical, "image/png")]}),
        None,
        None,
    );
    let result = run(&provider, "screenshot").await;
    assert_exit_code(&result, 0);
    assert_eq!(result["content"].as_array().unwrap().len(), 1, "{result}");
    assert!(report(&result).contains("[1 image(s) not shown to the model"));
}

#[tokio::test]
async fn ten_distinct_images_forward_eight_with_a_limit_note() {
    let store = Arc::new(TypedStore::default());
    let sequence = (0..10u8)
        .map(|i| json!({"content":[image_data(&harnx_core::crypto::base64_encode([i]))]}))
        .collect();
    let (provider, _ctx) = typed_harness(json!({"content":[]}), sequence, &store, true);
    let result = run(
        &provider,
        "for i in 0 1 2 3 4 5 6 7 8 9; do screenshot; done",
    )
    .await;
    assert_exit_code(&result, 0);
    assert_eq!(links(&result).len(), 8, "{result}");
    assert!(
        report(&result).contains("[2 image(s) not shown to the model: over the limit of 8 images"),
        "{result}"
    );
}

/// Each failure shape: a stored image and a link were printed, nothing is
/// fetched or attached, and the report counts what wasn't shown.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failed_runs_attach_and_fetch_nothing_and_count_the_markers() {
    let printed = "screenshot; screenshot; screenshot";
    for (name, script, timeout) in [
        ("exit 1", format!("{printed}; exit 1"), None),
        ("timeout", format!("{printed}; sleep 30"), Some(1)),
        (
            "execution limit",
            format!("{printed}; while true; do :; done"),
            Some(60),
        ),
    ] {
        let store = Arc::new(TypedStore::default());
        let canonical = store.put_canonical("image/png", b"canonical".to_vec());
        let (provider, _ctx) = typed_harness(
            json!({"content":[image()]}),
            vec![json!({"content":[link_block(&canonical, "image/png")]})],
            &store,
            true,
        );
        let mut arguments = json!({"script": script});
        if let Some(timeout) = timeout {
            arguments["timeout_secs"] = json!(timeout);
        }
        let Err(ToolError::Recoverable(error)) = call(&provider, arguments).await else {
            panic!("{name}: expected a recoverable failure");
        };
        let payload = partial_result_of(&error).unwrap();
        let expected_status = match name {
            "timeout" => "timed_out",
            _ => "error",
        };
        assert_eq!(payload["status"], expected_status, "{name}: {payload}");
        if name == "execution limit" {
            assert!(payload["limit_hit"].is_string(), "{payload}");
        }
        assert_eq!(payload["content"].as_array().unwrap().len(), 1, "{name}");
        assert!(
            report(payload).contains(
                "[2 image marker(s) on stdout not shown to the model because the script failed]"
            ),
            "{name}: {payload}"
        );
        assert_eq!(store.fetch_count(), 0, "{name}: no fetch on failure");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn parent_abort_while_a_link_is_fetched_ends_the_run_aborted() {
    let (store, mut started) = TypedStore::gated();
    let canonical = store.put_canonical("image/png", b"canonical".to_vec());
    let (provider, _ctx) = typed_harness(
        json!({"content":[link_block(&canonical, "image/png")]}),
        vec![],
        &store,
        true,
    );
    let abort = create_abort_signal();
    let task_abort = abort.clone();
    let task = tokio::spawn(async move {
        provider
            .call_tool("bash", json!({"script":"screenshot"}), &task_abort)
            .await
    });
    tokio::time::timeout(Duration::from_secs(5), started.recv())
        .await
        .unwrap()
        .unwrap();
    abort.set_ctrlc();
    let result = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
    let Err(ToolError::Fatal(error)) = result else {
        panic!("a parent abort must never yield a successful result");
    };
    let payload = partial_result_of(&error).unwrap();
    assert_eq!(payload["status"], "cancelled");
    assert_eq!(payload["content"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn operator_commands_resolve_and_forward_nothing() {
    let store = Arc::new(TypedStore::default());
    let canonical = store.put_canonical("image/png", b"canonical".to_vec());
    let (provider, _ctx) = harness_with_post_hook(
        json!({"content":[image()]}),
        HarnessOptions {
            store: Some(store.clone()),
            fetcher: Some(store.clone()),
            fail: false,
            mutation: None,
            sequence: vec![json!({"content":[link_block(&canonical, "image/png")]})],
            operator: true,
        },
    );
    let blobs = store.blob_count();
    let result = run(&provider, "screenshot; screenshot").await;
    assert_exit_code(&result, 0);
    // Both markers reach stdout, but the operator, not a model, reads it.
    assert_eq!(result["stdout"].as_str().unwrap().lines().count(), 2);
    assert_eq!(result["content"].as_array().unwrap().len(), 1, "{result}");
    assert!(!report(&result).contains("not shown to the model"));
    assert_eq!(store.fetch_count(), 0, "no link is looked up");
    // Only the inline image the screenshot returned is stored.
    assert_eq!(store.blob_count(), blobs + 1);
}

#[tokio::test]
async fn a_partial_marker_cut_by_the_capture_limit_is_not_forwarded() {
    let store = Arc::new(TypedStore::default());
    let (provider, _ctx) = typed_harness(json!({"content":[image()]}), vec![], &store, true);
    // Fill stdout to just under the 1 MiB capture cap, then print the marker,
    // which the cap cuts mid-line.
    let result = run(
        &provider,
        "head -c 1048500 /dev/zero | tr '\\0' 'x'; screenshot",
    )
    .await;
    assert_exit_code(&result, 0);
    assert_eq!(result["stdout_truncated"], true, "{}", result["limit_hit"]);
    assert!(
        report(&result).contains("[attachment: cid:media:"),
        "{result}"
    );
    assert_eq!(result["content"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn script_usage_reads_the_report_and_no_base64_is_stored() {
    use harnx_core::session::{SessionLogEntry, ToolOutput};
    let store = Arc::new(TypedStore::default());
    let (provider, _ctx) = typed_harness(json!({"content":[image()]}), vec![], &store, true);
    let result = run(&provider, "screenshot").await;
    assert_eq!(links(&result).len(), 1, "{result}");
    assert!(!result.to_string().contains(PNG));
    let call = harnx_core::tool::ToolCall {
        name: "bash".into(),
        arguments: json!({"script": "screenshot"}),
        id: Some("a".into()),
        thought_signature: None,
        reasoning_provenance: None,
    };
    let entries = vec![
        (
            0,
            SessionLogEntry::ToolCalls {
                text: String::new(),
                thought: None,
                calls: vec![call],
                timestamp: None,
                fence_token: None,
            },
        ),
        (
            1,
            SessionLogEntry::ToolResults {
                results: vec![ToolOutput {
                    id: Some("a".into()),
                    name: "bash".into(),
                    output: result.clone(),
                    markdown: None,
                    content: vec![],
                    user_surfaces: vec![],
                    switch_agent: None,
                    coalesce_key: None,
                }],
                handoff_selection: None,
                timestamp: None,
            },
        ),
        (
            2,
            SessionLogEntry::TurnEnd {
                context_tokens: None,
                through_seq: 0,
                fence_token: 0,
                timestamp: None,
                usage: None,
            },
        ),
    ];
    let usage = crate::script_usage::analyze_session(&entries, &Default::default());
    let [run] = usage.scripts.as_slice() else {
        panic!("one script run expected: {result}");
    };
    assert_eq!(run.status, "ok");
    assert_eq!(run.failure, None);
    assert_eq!(run.inner.len(), 1, "{result}");
    assert_eq!(run.inner[0].name, "screenshot");
}
