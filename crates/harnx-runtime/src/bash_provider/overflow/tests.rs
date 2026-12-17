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
        overflow_error: None,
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

mod strict_provider_regressions {
    use super::*;
    use crate::bash_provider::tests::ok as unwrap_ok;
    use crate::bash_provider::{BashEvalContextSlot, BashProvider, BashProviderConfig};
    use crate::config::BASH_TOOL_NAME;
    use harnx_core::abort::{create_abort_signal, AbortSignal};
    use harnx_core::instance::ServerScope;
    use harnx_core::partial_result::partial_result_of;
    use harnx_core::tool::{ToolDeclaration, ToolError, ToolProvider, ToolProviderOutput};
    use harnx_engine::tool::ToolEvalContext;
    use std::collections::{HashMap, HashSet};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct ProbeInner {
        calls: AtomicUsize,
        gate: Option<(
            tokio::sync::mpsc::UnboundedSender<()>,
            Arc<tokio::sync::Semaphore>,
        )>,
    }

    impl ProbeInner {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                calls: AtomicUsize::new(0),
                gate: None,
            })
        }

        fn gated(
            started: tokio::sync::mpsc::UnboundedSender<()>,
            release: Arc<tokio::sync::Semaphore>,
        ) -> Arc<Self> {
            Arc::new(Self {
                calls: AtomicUsize::new(0),
                gate: Some((started, release)),
            })
        }
    }

    #[async_trait::async_trait]
    impl ToolProvider for ProbeInner {
        fn name(&self) -> &str {
            "probe"
        }

        fn has_tool(&self, tool_name: &str) -> bool {
            matches!(tool_name, "side_effect" | "slow")
        }

        async fn call_tool(
            &self,
            name: &str,
            _args: Value,
            _abort: &AbortSignal,
        ) -> Result<ToolProviderOutput, ToolError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if name == "slow" {
                if let Some((started, release)) = &self.gate {
                    let _ = started.send(());
                    let _ = release.acquire().await.map(|p| p.forget());
                }
            }
            Ok(ToolProviderOutput::new(json!({
                "content": [{"type": "text", "text": "ok"}],
            })))
        }
    }

    fn strict_harness(
        inner: Arc<dyn ToolProvider>,
        full_payload: bool,
    ) -> (Arc<BashProvider>, Arc<ToolEvalContext>) {
        let slot = Arc::new(BashEvalContextSlot::default());
        let declarations: Vec<ToolDeclaration> = ["side_effect", "slow"]
            .into_iter()
            .map(|name| ToolDeclaration {
                coalesce: None,
                prompt: None,
                name: name.to_string(),
                description: format!("Call {name}."),
                parameters: serde_json::from_value(json!({"type": "object", "properties": {}}))
                    .unwrap(),
                mcp_tool_name: None,
                mcp_server_name: None,
                call_template: None,
                result_template: None,
                idempotent_hint: None,
                read_only_hint: None,
                kind: None,
            })
            .collect();
        let bash = Arc::new(BashProvider::new(BashProviderConfig {
            active: true,
            inner_declarations: declarations,
            base_providers: vec![inner.clone()],
            slot: Some(slot.clone()),
            payload_limit: None,
            script_shapes: Default::default(),
            full_payload,
        }));
        let ctx = slot.install(ToolEvalContext {
            structured_results: false,
            on_tool_call_completed: None,
            on_interaction: None,
            middleware_fn: None,
            work_boundary: None,
            instance_id: ServerScope::new(),
            tool_round: Some(1),
            render: None,
            providers: vec![bash.clone(), inner],
            allowed_tool_names: HashSet::new(),
            current_agent_package: None,
            handoff_targets: HashMap::new(),
            emit_tool_call_fn: Arc::new(|_, _| {}),
            emit_tool_result_fn: Arc::new(|_, _| {}),
            emit_tool_blocked_fn: Arc::new(|_, _| {}),
            emit_tool_update_fn: Arc::new(|_, _| {}),
            confirm_tool_use_fn: Arc::new(|_, _, _| panic!("no approval expected")),
            prepare_handoff_fn: None,
        });
        (bash, ctx)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn strict_mode_actual_provider_checks_exact_fit_overflow_and_script_preservation() {
        let probe = ProbeInner::new();
        for full_payload in [false, true] {
            let (bash, _ctx) = strict_harness(probe.clone(), full_payload);
            let abort = create_abort_signal();
            let baseline = unwrap_ok(
                bash.call_tool(
                    BASH_TOOL_NAME,
                    json!({"script": "printf 'alpha\\nbeta\\ngamma\\n'", "on_overflow": "head_tail"}),
                    &abort,
                )
                .await,
            );
            let exact = serde_json::to_vec(&baseline.value).unwrap().len();

            let fit = unwrap_ok(
                bash.call_tool(
                    BASH_TOOL_NAME,
                    json!({
                        "script": "printf 'alpha\\nbeta\\ngamma\\n'",
                        "on_overflow": "error",
                        "max_output_bytes": exact
                    }),
                    &abort,
                )
                .await,
            );
            assert_eq!(fit.value, baseline.value);

            let Err(ToolError::Recoverable(error)) = bash
                .call_tool(
                    BASH_TOOL_NAME,
                    json!({
                        "script": "printf 'alpha\\nbeta\\ngamma\\n'",
                        "on_overflow": "error",
                        "max_output_bytes": exact - 1
                    }),
                    &abort,
                )
                .await
            else {
                panic!("expected recoverable overflow for full_payload={full_payload}");
            };
            let msg = format!("{error:#}");
            assert!(msg.contains("on_overflow=error"), "{msg}");
            assert!(
                msg.contains(&format!("effective budget={}", exact - 1)),
                "{msg}"
            );
            assert!(
                msg.contains("output delivery failed, not execution"),
                "{msg}"
            );
            assert!(msg.contains("Do not blindly rerun side effects"), "{msg}");
            let partial = partial_result_of(&error).unwrap();
            assert_eq!(partial["status"], "ok");
            assert_eq!(partial["exit_code"], 0);
            assert_eq!(partial["details_omitted"], true);
            assert_eq!(partial["stdout_truncated"], true);
        }

        // Strict mode also honors >1000 lines without silent 250/750 windowing when within budget,
        // and rejects outline+selection pre-execution without running the script.
        let (bash, _ctx) = strict_harness(probe.clone(), false);
        let abort = create_abort_signal();
        let many = unwrap_ok(
            bash.call_tool(
                BASH_TOOL_NAME,
                json!({"script": "for i in $(seq 1 1200); do echo \"row-$i\"; done", "on_overflow": "error"}),
                &abort,
            )
            .await,
        );
        let text = many.value["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("row-600\n"), "{text}");
        assert!(!text.contains("lines removed"), "{text}");

        let before = probe.calls.load(Ordering::SeqCst);
        let Err(ToolError::Recoverable(conflict)) = bash
            .call_tool(
                BASH_TOOL_NAME,
                json!({"script": "side_effect", "on_overflow": "outline", "head_lines": 1}),
                &abort,
            )
            .await
        else {
            panic!("outline + head_lines must fail");
        };
        assert!(format!("{conflict:#}").contains("cannot combine"));
        assert_eq!(probe.calls.load(Ordering::SeqCst), before);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn strict_mode_actual_provider_enforces_capture_loss_and_head_only_complete_selection() {
        let (bash, _ctx) = strict_harness(ProbeInner::new(), false);
        let abort = create_abort_signal();
        let multiline_over_cap = "python3 -c 'for i in range(120000): print(\"line\", i)'";

        let Err(ToolError::Recoverable(err)) = bash
            .call_tool(
                BASH_TOOL_NAME,
                json!({
                    "script": multiline_over_cap,
                    "on_overflow": "error",
                    "max_output_bytes": 2_000_000
                }),
                &abort,
            )
            .await
        else {
            panic!("capture-truncated run must fail even under large max_output_bytes");
        };
        let msg = format!("{err:#}");
        assert!(msg.contains("backend capture discarded output"), "{msg}");
        let partial = partial_result_of(&err).unwrap();
        assert_eq!(partial["stdout_capture_truncated"], true);
        assert_eq!(partial["capture_limited"], true);

        // Head-only selection whose requested lines are completely captured succeeds.
        for args in [
            json!({"script": multiline_over_cap, "on_overflow": "error", "head_lines": 3}),
            json!({"script": multiline_over_cap, "on_overflow": "error", "head_lines": 3, "tail_lines": 0}),
        ] {
            let ok = unwrap_ok(bash.call_tool(BASH_TOOL_NAME, args, &abort).await);
            let text = ok.value["content"][0]["text"].as_str().unwrap();
            assert!(text.contains("line 0\nline 1\nline 2\n"), "{text}");
            assert!(!text.contains("line 3"), "{text}");
            assert!(text.contains("backend capture limit"), "{text}");
        }

        // Tail selection on capture-truncated stream must fail (tail was discarded).
        for args in [
            json!({"script": multiline_over_cap, "on_overflow": "error", "tail_lines": 1}),
            json!({"script": multiline_over_cap, "on_overflow": "error", "head_lines": 1, "tail_lines": 1}),
        ] {
            let Err(ToolError::Recoverable(tail_err)) =
                bash.call_tool(BASH_TOOL_NAME, args, &abort).await
            else {
                panic!("tail selection past capture limit must fail");
            };
            assert!(format!("{tail_err:#}").contains("backend capture discarded output"));
        }

        // Single line >1 MiB cut before any newline has zero complete captured lines.
        let Err(ToolError::Recoverable(cut_head_err)) = bash
            .call_tool(
                BASH_TOOL_NAME,
                json!({
                    "script": "python3 -c 'print(\"x\" * 1100000, end=\"\")'",
                    "on_overflow": "error",
                    "head_lines": 1
                }),
                &abort,
            )
            .await
        else {
            panic!("mid-line capture cut must fail head_lines=1");
        };
        assert!(format!("{cut_head_err:#}").contains("backend capture discarded output"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn strict_mode_preserves_nonzero_status_without_misleading_execution_claim_and_allows_literal_ufffd(
    ) {
        let (bash, _ctx) = strict_harness(ProbeInner::new(), false);
        let abort = create_abort_signal();
        let Err(ToolError::Recoverable(err)) = bash
            .call_tool(
                BASH_TOOL_NAME,
                json!({
                    "script": "printf '%05000d\\n' 0; exit 7",
                    "on_overflow": "error",
                    "max_output_bytes": 500
                }),
                &abort,
            )
            .await
        else {
            panic!("nonzero overflowing script must fail");
        };
        let msg = format!("{err:#}");
        assert!(msg.contains("exit code 7"), "{msg}");
        assert!(msg.contains("status=error, exit_code=7"), "{msg}");
        assert!(
            msg.contains("independently of script execution status"),
            "{msg}"
        );
        assert!(!msg.contains("not execution"), "{msg}");
        let partial = partial_result_of(&err).unwrap();
        assert_eq!(partial["status"], "error");
        assert_eq!(partial["exit_code"], 7);
        assert_eq!(partial["details_omitted"], true);

        // Literal valid UTF-8 U+FFFD is legitimate text (not a backend decode-loss signal);
        // presentation sanitization still strips U+FFFD while strict mode permits delivery.
        let literal = unwrap_ok(
            bash.call_tool(
                BASH_TOOL_NAME,
                json!({
                    "script": "python3 -c 'print(\"ok-\\ufffd-done\")'",
                    "on_overflow": "error"
                }),
                &abort,
            )
            .await,
        );
        assert_eq!(literal.value["status"], "ok");
        assert_eq!(literal.value["exit_code"], 0);
        assert!(
            literal.value["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("ok--done"),
            "{}",
            literal.value
        );

        let mut stderr_cut = outcome("ok\n");
        stderr_cut.stderr_truncated = true;
        stderr_cut.params.on_overflow = Some(OverflowMode::Error);
        stderr_cut.prepare(None, None, &abort).await;
        let Err(ToolError::Recoverable(cut_err)) = stderr_cut.into_provider_result() else {
            panic!("typed stderr_truncated flag must still fail strict mode");
        };
        assert!(format!("{cut_err:#}").contains("backend capture discarded output"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn strict_mode_cancellation_remains_fatal_and_preserves_partial_result() {
        let abort = create_abort_signal();
        let mut aborted_outcome = outcome(&"x\n".repeat(3000));
        aborted_outcome.params.on_overflow = Some(OverflowMode::Error);
        aborted_outcome.params.max_output_bytes = Some(100);
        abort.set_ctrlc();
        aborted_outcome.prepare(None, None, &abort).await;
        let Err(ToolError::Fatal(fatal_err)) = aborted_outcome.into_provider_result() else {
            panic!("aborted strict outcome must stay Fatal");
        };
        let partial = partial_result_of(&fatal_err).unwrap();
        assert_eq!(partial["status"], "cancelled");
        assert_eq!(partial["details_omitted"], true);
        assert!(!partial.to_string().contains("not execution"));

        let (started_tx, mut started_rx) = tokio::sync::mpsc::unbounded_channel();
        let release = Arc::new(tokio::sync::Semaphore::new(0));
        let (bash, _ctx) = strict_harness(ProbeInner::gated(started_tx, release), false);
        let live_abort = create_abort_signal();
        let call = tokio::spawn({
            let bash = bash.clone();
            let live_abort = live_abort.clone();
            async move {
                bash.call_tool(
                    BASH_TOOL_NAME,
                    json!({
                        "script": "echo hi; slow",
                        "on_overflow": "error",
                        "max_output_bytes": 1
                    }),
                    &live_abort,
                )
                .await
            }
        });
        tokio::time::timeout(std::time::Duration::from_secs(5), started_rx.recv())
            .await
            .expect("slow inner call started")
            .unwrap();
        live_abort.set_ctrlc();
        let Err(ToolError::Fatal(live_fatal)) =
            tokio::time::timeout(std::time::Duration::from_secs(5), call)
                .await
                .unwrap()
                .unwrap()
        else {
            panic!("live aborted strict run must stay Fatal");
        };
        let live_partial = partial_result_of(&live_fatal).unwrap();
        assert_eq!(live_partial["status"], "cancelled");
    }
}
