use super::*;
use crate::bash_inner::media::{tests::MemoryStore, MediaStore};
use crate::bash_provider::BashToolParams;
use harnx_script::fs_attachments::AttachmentFetcher;
use std::sync::Arc;

struct PendingStore(tokio::sync::Notify);

#[async_trait::async_trait]
impl MediaStore for PendingStore {
    async fn store(
        &self,
        _url: &str,
    ) -> anyhow::Result<crate::nats_attachments::ExternalizedAttachment> {
        self.0.notify_one();
        std::future::pending().await
    }
}

#[tokio::test]
async fn cancellation_during_overflow_retention_is_terminal_and_preserves_partial_output() {
    let store = Arc::new(PendingStore(tokio::sync::Notify::new()));
    let media: Arc<dyn MediaStore> = store.clone();
    let abort = harnx_core::abort::create_abort_signal();
    let mut output = outcome(&json!({"data":"x".repeat(20_000)}).to_string());
    output.params.on_overflow = Some(OverflowMode::Outline);
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        tokio::join!(output.prepare(Some(media.as_ref()), None, &abort), async {
            store.0.notified().await;
            abort.set_ctrlc();
        });
    })
    .await
    .unwrap();
    let Err(harnx_core::tool::ToolError::Fatal(error)) = output.into_provider_result() else {
        panic!("parent abort must be fatal");
    };
    let payload = harnx_core::partial_result::partial_result_of(&error).unwrap();
    assert_eq!(payload["status"], "cancelled");
    assert!(payload.to_string().contains("diagnostic-tail"));
    assert!(!payload.to_string().contains("table of contents"));
    assert!(payload.to_string().contains("Outline unavailable"));
    assert!(serde_json::to_vec(payload).unwrap().len() <= 4096);
}

#[tokio::test]
async fn fallback_bounds_error_and_trace_metadata_without_losing_failure_or_capture_truth() {
    for budget in [0, 512, 1024, 4096] {
        let mut output = outcome(&"captured output\n".repeat(3000));
        output.status = "error";
        output.exit_code = 7;
        output.stdout_truncated = true;
        output.error = Some("error metadata".repeat(10_000));
        output.limit_hit = Some("capture metadata".repeat(10_000));
        output.trace = (0..24)
            .map(|i| crate::bash_inner::InnerTraceEntry {
                start_seq: i,
                call_id: format!("call_{i}"),
                name: format!("tool_{i}_{}", "name".repeat(100)),
                args_summary: "argument".repeat(15),
                status: crate::bash_inner::InnerTraceStatus::Ok,
                bytes: 0,
                duration_ms: 0,
            })
            .collect();
        output.params.on_overflow = Some(OverflowMode::Outline);
        output.params.max_output_bytes = Some(budget);
        output.prepare_overflow(None).await;
        let payload = output.payload();
        assert!(serde_json::to_vec(&payload).unwrap().len() <= budget.max(450));
        assert_eq!(payload["status"], "error");
        assert_eq!(payload["exit_code"], 7);
        assert_eq!(payload["stdout_capture_truncated"], true);
        assert_eq!(payload["capture_limited"], true);
        assert_eq!(payload["details_omitted"], true);
        assert!(payload.to_string().contains("Outline unavailable"));
    }
}

fn outcome(source: &str) -> BashOutcome {
    BashOutcome {
        status: "ok",
        exit_code: 0,
        stdout: source.into(),
        stderr: "diagnostic-tail\n".into(),
        stdout_truncated: false,
        stderr_truncated: false,
        limit_hit: None,
        error: None,
        trace: vec![],
        trace_dropped: 0,
        first_failed: None,
        vfs_files: Vec::new(),
        params: BashToolParams {
            max_output_bytes: Some(4096),
            ..Default::default()
        },
        aborted: false,
        full_payload: false,
        prepared_payload: None,
        images: Default::default(),
    }
}

#[tokio::test]
async fn overflow_retains_exact_original_and_bounds_model_payload() {
    let source = json!({"first":"x".repeat(20_000),"target":42}).to_string();
    let store = Arc::new(MemoryStore::default());
    let media: Arc<dyn MediaStore> = store.clone();
    let mut output = outcome(&source);
    output.prepare_overflow(Some(media.as_ref())).await;
    let payload = output.payload();
    let text = payload["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("table of contents"), "{text}");
    assert!(text.contains("diagnostic-tail"));
    assert!(serde_json::to_vec(&payload).unwrap().len() <= 4096);
    let data_url = format!(
        "data:text/plain;base64,{}",
        harnx_core::crypto::base64_encode(&source)
    );
    let retained = media.store(&data_url).await.unwrap();
    assert_eq!(
        store.fetch(&retained.cid, u64::MAX).await.unwrap(),
        source.as_bytes()
    );
    assert!(text.contains(&retained.cid));
    assert!(text.contains("/attachments/"));
    assert!(text.contains("bytes 0:"));
    assert_eq!(payload["stdout_truncated"], true);
}

#[tokio::test]
async fn raw_scripts_explicit_controls_and_missing_originals_keep_fallback() {
    let source = json!({"data":"x".repeat(20_000)}).to_string();
    let media: Arc<dyn MediaStore> = Arc::new(MemoryStore::default());
    for case in 0..6 {
        let mut output = outcome(&source);
        match case {
            0 => output.full_payload = true,
            1 => output.params.head_lines = Some(1),
            2 => output.params.on_overflow = Some(OverflowMode::HeadTail),
            3 => output.stdout_truncated = true,
            4 => output.exit_code = 7,
            _ => {}
        }
        let before = output.payload();
        output
            .prepare_overflow(if case == 5 {
                None
            } else {
                Some(media.as_ref())
            })
            .await;
        assert_eq!(output.payload(), before, "case {case}");
    }
}

#[tokio::test]
async fn stderr_outline_can_fit_beside_plain_stdout_and_empty_stderr_is_not_cut() {
    let media: Arc<dyn MediaStore> = Arc::new(MemoryStore::default());
    let source = json!({"data":"x".repeat(20_000)}).to_string();
    let mut output = outcome(&source);
    output.stderr.clear();
    output.prepare_overflow(Some(media.as_ref())).await;
    assert_eq!(output.payload()["stderr_truncated"], false);
    let mut output = outcome(&"plain output\n".repeat(3000));
    output.stderr = source;
    output.prepare_overflow(Some(media.as_ref())).await;
    let payload = output.payload();
    let text = payload["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("table of contents"), "{text}");
    assert!(text.contains("stdout preview truncated"));
    assert!(serde_json::to_vec(&payload).unwrap().len() <= 4096);
}

#[tokio::test]
async fn explicit_outline_failure_has_a_bounded_notice() {
    let mut output = outcome(&"plain output\n".repeat(3000));
    output.params.on_overflow = Some(OverflowMode::Outline);
    output.prepare_overflow(None).await;
    let payload = output.payload();
    assert!(payload.to_string().contains("Outline unavailable"));
    assert!(serde_json::to_vec(&payload).unwrap().len() <= 4096);
}

#[tokio::test]
async fn unavailable_outline_preserves_small_streams_and_capture_truth() {
    let media: Arc<dyn MediaStore> = Arc::new(MemoryStore::default());
    let mut output = outcome("small stdout");
    output.stderr = "plain diagnostic\n".repeat(3000);
    output.params.on_overflow = Some(OverflowMode::Outline);
    output.prepare_overflow(None).await;
    let payload = output.payload();
    let text = payload["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("small stdout"));
    assert_eq!(payload["stdout_truncated"], false);
    let mut output = outcome(&json!({"data":"x".repeat(20_000)}).to_string());
    output.stderr = "captured stderr\n".repeat(3000);
    output.stderr_truncated = true;
    output.prepare_overflow(Some(media.as_ref())).await;
    let text = output.payload().to_string();
    assert!(text.contains("table of contents"));
    assert!(text.contains("captured preview only"));
    assert!(!text.contains("stderr preview truncated; original"));
}

#[tokio::test]
async fn failed_and_capture_cut_outline_preferences_keep_an_explicit_fallback() {
    for case in 0..3 {
        let mut output = outcome(&"plain output\n".repeat(3000));
        output.params.on_overflow = Some(OverflowMode::Outline);
        match case {
            0 => {
                output.status = "error";
                output.exit_code = 7;
            }
            1 => {
                output.aborted = true;
                output.status = "cancelled";
            }
            _ => {
                output.stdout = "captured prefix".into();
                output.stdout_truncated = true;
            }
        }
        let status = output.status;
        let code = output.exit_code;
        output.prepare_overflow(None).await;
        let payload = output.payload();
        assert!(payload.to_string().contains("Outline unavailable"));
        assert_eq!(payload["status"], status);
        assert_eq!(payload["exit_code"], code);
    }
}

#[tokio::test]
async fn runtime_both_streams_reserve_discovery_and_lossy_capture_is_declined() {
    let media: Arc<dyn MediaStore> = Arc::new(MemoryStore::default());
    let data: serde_json::Map<String, Value> = (0..100)
        .map(|i| (format!("item_{i}"), json!("payload".repeat(200))))
        .collect();
    let source = Value::Object(data).to_string();
    let mut output = outcome(&source);
    output.stderr = source;
    output.params.max_output_bytes = Some(6000);
    output.prepare_overflow(Some(media.as_ref())).await;
    let payload = output.payload();
    assert_eq!(payload.to_string().matches("table of contents").count(), 2);
    assert!(serde_json::to_vec(&payload).unwrap().len() <= 6000);
    let source = json!({"data":format!("{}\u{fffd}","x".repeat(20_000))}).to_string();
    let mut output = outcome(&source);
    let before = output.payload();
    output.prepare_overflow(Some(media.as_ref())).await;
    assert_eq!(output.payload(), before);
}

#[tokio::test]
async fn lossy_sibling_and_capture_fallback_do_not_claim_recoverable_bytes() {
    let media: Arc<dyn MediaStore> = Arc::new(MemoryStore::default());
    let mut output = outcome(&format!("{}\u{fffd}", "plain stdout\n".repeat(3000)));
    output.stderr = json!({"data":"x".repeat(20_000)}).to_string();
    output.prepare_overflow(Some(media.as_ref())).await;
    let text = output.payload().to_string();
    assert!(text.contains("table of contents"));
    assert!(text.contains("stdout captured lossy text; exact original bytes are unavailable"));
    assert!(!text.contains("stdout preview truncated; original"));
    let mut output = outcome(&"captured output\n".repeat(3000));
    output.stdout_truncated = true;
    output.params.on_overflow = Some(OverflowMode::Outline);
    output.prepare_overflow(None).await;
    let text = output.payload().to_string();
    assert!(text.contains("backend capture limit"));
    assert!(!text.contains("Use max_output_bytes to increase limit"));
}
