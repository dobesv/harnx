//! Script mode's `bash` provider (#2537).
//!
//! `bash` is script mode's tool name. While an agent's `bash_tools` resolves
//! to a non-empty inner set, the name is reserved: the model sees the
//! synthesized declaration (config::bash_declaration) and a `bash` call must
//! never fall through to an external tool of the same name — NATS registers
//! raw-name aliases and would win provider dispatch otherwise. This provider
//! claims the name at index 0 of `build_tool_providers`, ahead of the NATS
//! provider, and runs the BashKit backend with the inner-call executor.

use std::sync::{Arc, Mutex, Weak};

use anyhow::anyhow;
use async_trait::async_trait;
use harnx_core::abort::AbortSignal;
use harnx_core::partial_result::error_with_partial_result;
use harnx_core::safety::{sanitize_output_text, truncate_output, TruncateOpts};
use harnx_core::tool::{ToolError, ToolProgress, ToolProvider, ToolProviderOutput, ToolReplay};
use harnx_engine::tool::ToolEvalContext;
use harnx_script::{
    commands::{tool_commands, ToolSpec},
    BashKitBackend, CancellationToken, ScriptBackend, ScriptLimits,
};
use serde::Serialize;
use serde_json::{json, Value};

use crate::bash_inner::{
    InnerCallExecutor, InnerCallExecutorConfig, InnerProgressAggregator, InnerTraceEntry,
    InnerTraceStatus, PayloadLimit, ScriptInnerExecutor,
};
use crate::config::BASH_TOOL_NAME;

pub(crate) mod attachments;
mod discarded_files;
mod images;
mod overflow;
mod python_tools;
mod shebang;

/// Default `timeout_secs` for the `bash` tool, matching `bash_exec`.
pub const DEFAULT_BASH_TIMEOUT_SECS: u64 = 86_400;

/// Per-round handoff from the runtime to the provider (C6). The provider is
/// constructed before the round's `ToolEvalContext` exists, and the provider
/// trait has no context parameter, so the runtime builds the context, wraps
/// it in an `Arc`, and stores a weak reference here. The weak reference is
/// what breaks the context → provider → slot → context cycle: when the round
/// ends, the context and its providers drop together and the slot dangles
/// harmlessly. A missing slot means this execution path never offered a
/// context (operator contexts, orphan-repair reruns), and `bash` fails
/// closed with a recoverable error instead of dispatching.
#[derive(Default)]
pub struct BashEvalContextSlot(Mutex<Option<Weak<ToolEvalContext>>>);

impl BashEvalContextSlot {
    pub fn new() -> Arc<Self> {
        Arc::new(Self(Mutex::new(None)))
    }

    pub fn set(&self, context: &Arc<ToolEvalContext>) {
        *self.0.lock().expect("bash context slot lock") = Some(Arc::downgrade(context));
    }

    /// Wrap one command's evaluation context, store the weak reference, and
    /// hand back the strong owner (#2630). The caller must keep the returned
    /// `Arc` alive for the whole run: the slot can only upgrade the `Weak`
    /// while it lives. Because the slot stores a `Weak`, dropping the owner
    /// releases the context with no retained cycle.
    pub fn install(&self, context: ToolEvalContext) -> Arc<ToolEvalContext> {
        let context = Arc::new(context);
        self.set(&context);
        context
    }

    pub(crate) fn get(&self) -> Option<Arc<ToolEvalContext>> {
        self.0
            .lock()
            .expect("bash context slot lock")
            .as_ref()
            .and_then(Weak::upgrade)
    }
}

/// The in-process `bash` tool. One instance per tool round, built in
/// `build_tool_providers` with the round's resolved inner set and the base
/// provider list (everything except this provider, so recursive `bash`
/// dispatch is structurally impossible).
pub struct BashProvider {
    /// Captured once at provider construction (R2-3): the reservation flag
    /// must not flip between declaration exposure and execution.
    active: bool,
    specs: Vec<ToolSpec>,
    executor: InnerCallExecutor,
    slot: Option<Arc<BashEvalContextSlot>>,
    /// The declarations `specs` come from; Python's `tools` has exactly the
    /// tools the Bash commands have.
    declarations: Vec<harnx_core::tool::ToolDeclaration>,
    backend: BashKitBackend,
    attachment_fetcher: Option<Arc<dyn harnx_script::fs_attachments::AttachmentFetcher>>,
    media_store: Option<Arc<dyn crate::bash_inner::media::MediaStore>>,
    /// Operator commands read `stdout`, `stderr` and `trace` as fields; a
    /// model round gets them once, in the rendered report.
    full_payload: bool,
    /// The most recent run, so tests can inspect its image registry.
    #[cfg(test)]
    pub(crate) last_run: Mutex<Option<Arc<crate::bash_inner::InnerCallRun>>>,
}

/// Inputs resolved before a round's evaluation context exists.
pub struct BashProviderConfig {
    pub active: bool,
    pub inner_declarations: Vec<harnx_core::tool::ToolDeclaration>,
    pub base_providers: Vec<Arc<dyn ToolProvider>>,
    pub slot: Option<Arc<BashEvalContextSlot>>,
    pub payload_limit: Option<PayloadLimit>,
    /// Script-facing declarations of tool servers, by agent-visible tool name.
    pub script_shapes: std::collections::BTreeMap<String, crate::ScriptShape>,
    /// Operator commands read `stdout`, `stderr` and `trace` as fields; a
    /// model round gets them once, in the rendered report.
    pub full_payload: bool,
}

/// Command-scoped inputs for one operator Bash script call (#2630).
///
/// Unlike ordinary rounds, the `bash` provider's activation and catalog come
/// from the command itself, not the active agent's `bash_tools`: the provider
/// stays active even when the admitted inner catalog is empty (pure shell),
/// and operator-script runs carry runtime-local inner consent. Ordinary
/// construction never supplies these inputs.
#[derive(Debug, Clone)]
pub struct CommandBashInputs {
    /// The command's resolved inner declarations; may be empty. The executor
    /// allowlist and the script command catalog derive from this same set.
    pub inner_declarations: Vec<harnx_core::tool::ToolDeclaration>,
}

impl CommandBashInputs {
    /// The synthetic outer `bash` declaration for this command's catalog.
    pub fn bash_declaration(&self) -> harnx_core::tool::ToolDeclaration {
        crate::config::synthesize_bash_declaration(&self.inner_declarations)
    }
}

/// A mapping the script layer cannot read is treated as no mapping.
pub(crate) fn output_mapping(
    output: &harnx_toolset::ScriptOutput,
) -> Option<harnx_script::commands::OutputMapping> {
    serde_json::from_value(serde_json::to_value(output).ok()?).ok()
}

struct ScriptInvocation<'a> {
    tool_round: Option<u64>,
    abort: &'a AbortSignal,
    progress: Arc<dyn ToolProgress>,
}

impl BashProvider {
    pub fn new(config: BashProviderConfig) -> Self {
        let BashProviderConfig {
            active,
            inner_declarations,
            base_providers,
            slot,
            payload_limit,
            script_shapes,
            full_payload,
        } = config;
        let allowed = inner_declarations
            .iter()
            .map(|declaration| declaration.name.clone())
            .collect();
        let mut config = InnerCallExecutorConfig::new(allowed, base_providers);
        config.structured_results = true;
        if let Some(payload_limit) = payload_limit {
            config = config.with_payload_limit(payload_limit);
        }
        let specs = inner_declarations
            .iter()
            .map(|declaration| ToolSpec {
                name: declaration.name.clone(),
                description: declaration.description.clone(),
                schema: declaration.parameters.as_value().clone(),
                output: script_shapes
                    .get(&declaration.name)
                    .and_then(|shape| shape.output.as_ref())
                    .and_then(output_mapping),
                output_schema: script_shapes
                    .get(&declaration.name)
                    .and_then(|shape| shape.output_schema.clone()),
            })
            .collect();
        Self {
            active,
            specs,
            declarations: inner_declarations,
            executor: InnerCallExecutor::new(config),
            slot,
            backend: BashKitBackend,
            attachment_fetcher: None,
            media_store: None,
            full_payload,
            #[cfg(test)]
            last_run: Mutex::new(None),
        }
    }

    pub(crate) fn with_attachment_fetcher(
        mut self,
        fetcher: Option<Arc<dyn harnx_script::fs_attachments::AttachmentFetcher>>,
    ) -> Self {
        self.attachment_fetcher = fetcher;
        self
    }

    pub(crate) fn with_media_store(
        mut self,
        store: Option<Arc<dyn crate::bash_inner::media::MediaStore>>,
    ) -> Self {
        self.media_store = store;
        self
    }

    fn context_slot(&self) -> Result<Arc<ToolEvalContext>, ToolError> {
        self.slot
            .as_ref()
            .and_then(|slot| slot.get())
            .ok_or_else(|| {
                ToolError::Recoverable(anyhow!(
                    "the reserved '{BASH_TOOL_NAME}' tool cannot run scripts in this execution context"
                ))
            })
    }

    /// Python's `tools`, over the tools the Bash commands have; none when the
    /// provider has no tools, so Python there stays as it was.
    fn python_functions(
        &self,
        run: &Arc<crate::bash_inner::InnerCallRun>,
        abort: &AbortSignal,
        fatal: &Arc<std::sync::OnceLock<String>>,
    ) -> Option<harnx_script::ScriptPythonFunctions> {
        (!self.declarations.is_empty()).then(|| {
            python_tools::python_tools(
                Arc::clone(run),
                abort.clone(),
                &self.declarations,
                Arc::clone(fatal),
            )
        })
    }

    async fn run_script(
        &self,
        arguments: Value,
        invocation: ScriptInvocation<'_>,
    ) -> Result<ToolProviderOutput, ToolError> {
        let ScriptInvocation {
            tool_round,
            abort,
            progress,
        } = invocation;
        let mut params = BashToolParams::parse(arguments)?;
        let script = params
            .script
            .clone()
            .ok_or_else(|| ToolError::Recoverable(anyhow!("bash requires a 'script' string")))?;
        let script = shebang::dispatch(script)?;
        let env = script_env(params.env.take())?;

        let context = self.context_slot()?;
        let aggregator = Arc::new(InnerProgressAggregator::new(progress));
        let run = Arc::new(
            self.executor
                .begin_run(&context, tool_round, Some(aggregator))
                .with_media(self.media_store.clone()),
        );
        #[cfg(test)]
        self.remember_run(&run);
        let adapter = Arc::new(ScriptInnerExecutor::new(Arc::clone(&run), abort.clone()));
        let commands = tool_commands(self.specs.clone(), adapter).map_err(|error| {
            ToolError::Recoverable(anyhow!("bash tool commands failed to register: {error}"))
        })?;

        let fatal = Arc::new(std::sync::OnceLock::new());
        let python_functions = self.python_functions(&run, abort, &fatal);
        let limits = ScriptLimits {
            timeout_secs: params.timeout_secs.unwrap_or(DEFAULT_BASH_TIMEOUT_SECS),
            ..ScriptLimits::default()
        };
        // Bridge the parent abort into the backend's cancellation token: no
        // detached watcher, the provider future owns the select. On abort we
        // cancel the token and still await the backend so pending local work
        // is dropped and the trace keeps its cancelled rows.
        let token = CancellationToken::new();
        let run_fut = self.backend.run(harnx_script::ScriptRequest {
            env,
            script: &script,
            python_functions,
            limits,
            commands,
            fs_mounts: vec![attachments::mount(self.attachment_fetcher.clone())],
            cancel: token.clone(),
        });
        tokio::pin!(run_fut);
        let mut result = tokio::select! {
            result = &mut run_fut => result,
            _ = harnx_core::abort::wait_abort_signal(abort) => {
                token.cancel();
                (&mut run_fut).await
            }
        };
        python_tools::report_fatal(&mut result, fatal.get());

        self.finish(result, abort, &run, params).await
    }

    /// Turn the backend's result into the tool result: select stdout images,
    /// then build the report inside the parent-abort race.
    async fn finish(
        &self,
        result: harnx_script::ScriptRun,
        abort: &AbortSignal,
        run: &crate::bash_inner::InnerCallRun,
        params: BashToolParams,
    ) -> Result<ToolProviderOutput, ToolError> {
        let mut outcome = BashOutcome::new(result, abort, run, params, self.full_payload);
        outcome
            .prepare(
                self.media_store.as_deref(),
                self.attachment_fetcher.as_deref(),
                abort,
            )
            .await;
        outcome.into_provider_result()
    }

    #[cfg(test)]
    fn remember_run(&self, run: &Arc<crate::bash_inner::InnerCallRun>) {
        *self.last_run.lock().expect("last bash run lock") = Some(Arc::clone(run));
    }
}

struct BashOutcome {
    status: &'static str,
    exit_code: i32,
    stdout: String,
    stderr: String,
    stdout_truncated: bool,
    stderr_truncated: bool,
    limit_hit: Option<String>,
    error: Option<String>,
    trace: Vec<crate::bash_inner::InnerTraceEntry>,
    /// Inner calls admitted over the trace-retention cap (256); their rows
    /// were dropped from `trace`, so the count is the only record left.
    trace_dropped: usize,
    /// First failed call of the run, kept separately from the trace so it
    /// survives trace retention (PR3 review F13).
    first_failed: Option<crate::bash_inner::InnerTraceEntry>,
    /// Sorted files the script left in its in-memory filesystem, which the
    /// run discarded.
    vfs_files: Vec<String>,
    params: BashToolParams,
    aborted: bool,
    full_payload: bool,
    prepared_payload: Option<Value>,
    overflow_error: Option<String>,
    /// Inner-call images whose markers reached stdout (#3200).
    images: images::StdoutImages,
}

struct RenderedStream<'a> {
    text: &'a str,
    truncated: bool,
}

impl BashOutcome {
    // qual:allow(iosp) — Own the retention/cancellation race and rebuild explicit fallback presentation only after marking the outcome cancelled.
    async fn prepare(
        &mut self,
        store: Option<&dyn crate::bash_inner::media::MediaStore>,
        fetcher: Option<&dyn harnx_script::fs_attachments::AttachmentFetcher>,
        abort: &AbortSignal,
    ) {
        tokio::select! {
            _ = self.prepare_presentation(store, fetcher) => {}
            _ = harnx_core::abort::wait_abort_signal(abort) => {}
        }
        // Recheck even when both futures became ready together. Never deliver
        // a success preview or image prepared before the parent cancellation
        // arrived.
        if abort.aborted() {
            self.aborted = true;
            self.status = "cancelled";
            self.prepared_payload = None;
            self.images.discard_resolution();
            self.prepare_overflow(None).await;
        }
    }

    /// Images first: their links shrink the budget the report is built in.
    async fn prepare_presentation(
        &mut self,
        store: Option<&dyn crate::bash_inner::media::MediaStore>,
        fetcher: Option<&dyn harnx_script::fs_attachments::AttachmentFetcher>,
    ) {
        let succeeded = self.succeeded();
        self.images.resolve(succeeded, store, fetcher).await;
        self.prepare_overflow(store).await;
    }

    /// The condition under which the result is a success, not an error.
    fn succeeded(&self) -> bool {
        self.status == "ok" && self.exit_code == 0 && !self.aborted
    }

    fn new(
        result: harnx_script::ScriptRun,
        abort: &AbortSignal,
        run: &crate::bash_inner::InnerCallRun,
        params: BashToolParams,
        full_payload: bool,
    ) -> Self {
        let trace = run.trace();
        // An operator command's output goes to the operator, not a model, so
        // nothing is matched: no links are fetched, stored or appended.
        let images = if full_payload {
            images::StdoutImages::default()
        } else {
            images::StdoutImages::new(images::match_markers(
                &result.stdout,
                result.stdout_truncated,
                &run.image_candidates(),
            ))
        };
        let trace_dropped = run.dropped_trace_entries();
        let first_failed = run.first_failed();
        let aborted = abort.aborted();
        let status = if aborted {
            "cancelled"
        } else {
            match result.status {
                harnx_script::ScriptStatus::Ok => "ok",
                harnx_script::ScriptStatus::Error => "error",
                harnx_script::ScriptStatus::TimedOut => "timed_out",
                harnx_script::ScriptStatus::Cancelled => "cancelled",
                harnx_script::ScriptStatus::Stopped => "stopped",
            }
        };
        Self {
            status,
            exit_code: result.exit_code,
            stdout: result.stdout,
            stderr: result.stderr,
            stdout_truncated: result.stdout_truncated,
            stderr_truncated: result.stderr_truncated,
            limit_hit: result.limit_hit,
            error: result.error.map(|error| sanitize_output_text(&error)),
            trace,
            trace_dropped,
            first_failed,
            vfs_files: result.vfs_files,
            params,
            aborted,
            full_payload,
            prepared_payload: None,
            overflow_error: None,
            images,
        }
    }

    fn truncate_opts(&self) -> TruncateOpts {
        // Same defaults as `bash_exec` (`truncate_opts_from`): head/tail
        // window plus a byte cap, per output stream.
        let defaults = TruncateOpts::default();
        TruncateOpts {
            head_lines: self.params.head_lines.unwrap_or(defaults.head_lines),
            tail_lines: self.params.tail_lines.unwrap_or(defaults.tail_lines),
            // Forwarded image links count against the result's budget, so
            // every report mode is built in what they leave.
            max_output_bytes: self
                .params
                .max_output_bytes
                .unwrap_or(defaults.max_output_bytes)
                .saturating_sub(self.images.link_bytes()),
            ..defaults
        }
    }

    /// First inner call that did not complete successfully, for the failure
    /// payload. Trace statuses are engine/transport statuses; the command
    /// layer's own error text is on stderr. The run's separately kept first
    /// failure wins: trace retention drops the oldest rows, so a failure
    /// early in a >256-call run can be absent from the trace itself
    /// (PR3 review F13).
    fn failed_call(&self) -> Option<Value> {
        let entry = self.first_failed.as_ref().or_else(|| {
            self.trace.iter().find(|entry| {
                !matches!(
                    entry.status,
                    InnerTraceStatus::Ok | InnerTraceStatus::Cancelled
                )
            })
        })?;
        Some(json!({
            "name": entry.name,
            "args_summary": entry.args_summary,
            "status": entry.status.as_str(),
            "call_id": entry.call_id,
        }))
    }

    fn trace_json(&self) -> Vec<Value> {
        self.trace
            .iter()
            .map(|entry| {
                json!({
                    "call_id": entry.call_id,
                    "name": entry.name,
                    "args_summary": entry.args_summary,
                    "status": entry.status.as_str(),
                    "bytes": entry.bytes,
                    "duration_ms": entry.duration_ms,
                })
            })
            .collect()
    }

    fn message(&self) -> String {
        match self.status {
            "ok" => format!("bash script completed with exit code {}", self.exit_code),
            "timed_out" => format!(
                "bash script timed out after {}s",
                self.params
                    .timeout_secs
                    .unwrap_or(DEFAULT_BASH_TIMEOUT_SECS)
            ),
            "cancelled" => "bash script was cancelled".to_string(),
            "stopped" => "bash script stopped unexpectedly; this tool does not support host stops"
                .to_string(),
            _ => format!("bash script failed with exit code {}", self.exit_code),
        }
    }

    fn truncate_stream(&self, text: &str, capture_truncated: bool) -> String {
        Self::truncate_stream_with_opts(text, capture_truncated, self.truncate_opts())
    }

    fn truncate_stream_with_opts(
        text: &str,
        capture_truncated: bool,
        mut opts: TruncateOpts,
    ) -> String {
        if capture_truncated {
            // Override truncation's own hints too, not only the fenced notice.
            opts.marker = Some("... [truncated at backend capture limit] ...".into());
        }
        truncate_output(text, &opts)
    }

    fn payload(&self) -> Value {
        self.prepared_payload
            .clone()
            .unwrap_or_else(|| self.payload_with_streams(None, None, [false; 2]))
    }

    fn payload_with_streams(
        &self,
        stdout_preview: Option<&str>,
        stderr_preview: Option<&str>,
        outlined: [bool; 2],
    ) -> Value {
        // Ported from `harnx-bash-tools/src/server/render.rs`
        // (`render_streams_block`): sanitize + truncate once, reuse for both
        // the JSON fields and the rendered report.
        let stdout_sanitized = sanitize_output_text(&self.stdout);
        let stdout = stdout_preview
            .map(str::to_owned)
            .unwrap_or_else(|| self.truncate_stream(&stdout_sanitized, self.stdout_truncated));
        let stderr_sanitized = sanitize_output_text(&self.stderr);
        let stderr = stderr_preview
            .map(str::to_owned)
            .unwrap_or_else(|| self.truncate_stream(&stderr_sanitized, self.stderr_truncated));
        let stdout_truncated = self.stdout_truncated || stdout != stdout_sanitized;
        let stderr_truncated = self.stderr_truncated || stderr != stderr_sanitized;
        let rendered = self.render(
            RenderedStream {
                text: &stdout,
                truncated: stdout_truncated && !outlined[0],
            },
            RenderedStream {
                text: &stderr,
                truncated: stderr_truncated && !outlined[1],
            },
        );
        let mut payload = json!({
            "status": self.status,
            "exit_code": self.exit_code,
            "stdout": stdout,
            "stderr": stderr,
            "stdout_truncated": stdout_truncated,
            "stderr_truncated": stderr_truncated,
            "limit_hit": self.limit_hit,
            "trace": self.trace_json(),
            // `content` text mirrors the native toolset envelope so the
            // display markdown falls back to the rendered report.
            "content": [{"type": "text", "text": rendered}],
        });
        self.drop_raw_output_fields(&mut payload);
        if let Some(error) = &self.error {
            payload["error"] = json!(error);
        }
        if self.trace_dropped > 0 {
            // Inner calls over the 256-row trace cap; their rows are gone,
            // so the count is the only record left (PR3 review F13).
            payload["trace_dropped"] = json!(self.trace_dropped);
        }
        if let Some(failed_call) = self.failed_call() {
            payload["failed_call"] = failed_call;
        }
        payload
    }

    /// The raw streams and trace repeat what the rendered report already
    /// says, so only operator commands keep them. Removal keeps the other
    /// keys in order.
    fn drop_raw_output_fields(&self, payload: &mut Value) {
        if self.full_payload {
            return;
        }
        if let Some(object) = payload.as_object_mut() {
            for key in ["stdout", "stderr", "trace"] {
                object.shift_remove(key);
            }
        }
    }

    /// YAML front matter + fenced stdout/stderr + trace lines, in the
    /// `bash_exec` report shape.
    fn render(&self, stdout: RenderedStream<'_>, stderr: RenderedStream<'_>) -> String {
        let mut out = self.render_header();
        out.push_str(&render_stream_block(
            "stdout",
            stdout.text,
            stdout.truncated,
            self.stdout_truncated,
        ));
        out.push('\n');
        out.push_str(&render_stream_block(
            "stderr",
            stderr.text,
            stderr.truncated,
            self.stderr_truncated,
        ));
        // Before the trace heading, where `script-usage` doesn't parse rows.
        for note in self.image_notes() {
            out.push('\n');
            out.push_str(&note);
        }
        self.render_trace(&mut out);
        out
    }

    /// The fenced YAML front matter.
    fn render_header(&self) -> String {
        #[derive(Serialize)]
        struct YamlHeader<'a> {
            status: &'a str,
            exit_code: i32,
            #[serde(skip_serializing_if = "Option::is_none")]
            limit_hit: Option<&'a str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            error: Option<&'a str>,
            total_lines: usize,
            total_bytes: usize,
        }
        // `bash_exec` sums stdout+stderr for the header totals
        // (`harnx-bash-tools/src/server/exec.rs`); a stderr-only failure
        // must not report 0/0 (PR3 review F10).
        let total_lines = self.stdout.lines().count() + self.stderr.lines().count();
        let total_bytes = self.stdout.len() + self.stderr.len();
        let yaml = serde_yaml::to_string(&YamlHeader {
            status: self.status,
            exit_code: self.exit_code,
            limit_hit: self.limit_hit.as_deref(),
            error: self.error.as_deref(),
            total_lines,
            total_bytes,
        })
        .unwrap_or_default();
        // Appended by hand rather than serialized: each path must stay a
        // one-line quoted scalar whatever characters the script put in it.
        let discarded = discarded_files::discarded_files_yaml(&self.vfs_files);
        format!("```yaml\n{yaml}{discarded}```\n")
    }

    /// The inner call trace section, when any call ran.
    fn render_trace(&self, out: &mut String) {
        if self.trace.is_empty() {
            return;
        }
        out.push_str("\n## inner call trace\n");
        for line in trace_lines(&self.trace, self.first_failed.as_ref()) {
            out.push_str(&line);
            out.push('\n');
        }
        if self.trace_dropped > 0 {
            out.push_str(&format!(
                "- … {trace_dropped} further inner call(s) beyond the retained-trace cap\n",
                trace_dropped = self.trace_dropped
            ));
        }
    }

    fn image_notes(&self) -> Vec<String> {
        self.images.notes(self.succeeded())
    }

    fn into_provider_result(self) -> Result<ToolProviderOutput, ToolError> {
        let message = self.message();
        let mut payload = self.payload();
        if self.aborted {
            // Parent abort is terminal for the whole batch, per the provider
            // contract; the payload rides along in the error chain for
            // handlers that look for it.
            return Err(ToolError::Fatal(error_with_partial_result(
                anyhow!("{message}"),
                payload,
            )));
        }
        if let Some(reason) = &self.overflow_error {
            return Err(ToolError::Recoverable(error_with_partial_result(
                anyhow!("{message}; {reason}"),
                payload,
            )));
        }
        match self.status {
            "ok" if self.exit_code == 0 => {
                if let Some(content) = payload["content"].as_array_mut() {
                    content.extend(self.images.links());
                }
                Ok(ToolProviderOutput::new(payload))
            }
            _ => Err(ToolError::Recoverable(error_with_partial_result(
                anyhow!("{message}"),
                payload,
            ))),
        }
    }
}

/// Past this many inner calls the report stops listing each call: a loop over
/// hundreds of files would otherwise spend most of the report on rows that
/// all say `ok`.
const TRACE_DETAIL_LIMIT: usize = 10;

/// All inner calls of one tool that ended in one status.
struct TraceGroup<'a> {
    name: &'a str,
    status: InnerTraceStatus,
    count: u64,
    bytes: u64,
    duration_ms: u64,
}

/// Lines for the `## inner call trace` section: one per call up to the
/// limit, otherwise one per distinct `(name, status)` in first-appearance
/// order plus the first failure, which is the row worth reading.
fn trace_lines(trace: &[InnerTraceEntry], first_failed: Option<&InnerTraceEntry>) -> Vec<String> {
    if trace.len() <= TRACE_DETAIL_LIMIT {
        return trace
            .iter()
            .map(|entry| format!("- {}", entry.to_progress_line()))
            .collect();
    }
    let mut groups: Vec<TraceGroup> = Vec::new();
    for entry in trace {
        let known = groups
            .iter_mut()
            .find(|g| g.name == entry.name && g.status == entry.status);
        match known {
            Some(g) => {
                g.count += 1;
                g.bytes = g.bytes.saturating_add(entry.bytes);
                g.duration_ms = g.duration_ms.saturating_add(entry.duration_ms);
            }
            None => groups.push(TraceGroup {
                name: &entry.name,
                status: entry.status,
                count: 1,
                bytes: entry.bytes,
                duration_ms: entry.duration_ms,
            }),
        }
    }
    let mut lines: Vec<String> = groups
        .into_iter()
        .map(|g| {
            format!(
                "- {} ×{} {} {}B {}ms",
                g.name,
                g.count,
                g.status.as_str(),
                g.bytes,
                g.duration_ms
            )
        })
        .collect();
    if let Some(entry) = first_failed {
        lines.push(format!("first failure: {}", entry.to_progress_line()));
    }
    lines
}

/// One stream's fenced block with HTML markers, mirroring
/// `harnx-bash-tools/src/server/render.rs::render_stream_block`. Content is
/// already sanitized and truncated by the caller; this only formats.
fn render_stream_block(
    name: &str,
    content: &str,
    truncated: bool,
    capture_truncated: bool,
) -> String {
    let mut block = format!("<!-- start {name} -->\n```\n{content}");
    if capture_truncated {
        block.push_str(&format!(
            "\n\n[{name} truncated at the backend capture limit. Discarded output is unavailable.]"
        ));
    } else if truncated {
        block.push_str(&format!(
            "\n\n[{name} truncated. Use max_output_bytes, head_lines, or tail_lines to see more]"
        ));
    }
    block.push_str(&format!("\n```\n<!-- end {name} -->"));
    block
}

/// Validate the `env` argument before anything runs, so a bad name is an
/// ordinary tool error the model can correct rather than a failed script.
fn script_env(entries: Option<Vec<EnvVar>>) -> Result<harnx_script::ScriptEnv, ToolError> {
    harnx_script::ScriptEnv::new(
        entries
            .unwrap_or_default()
            .into_iter()
            .map(|entry| (entry.name, entry.value)),
    )
    .map_err(|error| ToolError::Recoverable(anyhow!("invalid bash env: {error}")))
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct EnvVar {
    name: String,
    value: String,
}

#[derive(Debug, Default, serde::Deserialize)]
struct BashToolParams {
    #[serde(default)]
    script: Option<String>,
    /// Taken out before the run; the outcome never needs the values.
    #[serde(default)]
    env: Option<Vec<EnvVar>>,
    #[serde(default)]
    timeout_secs: Option<u64>,
    #[serde(default)]
    head_lines: Option<usize>,
    #[serde(default)]
    tail_lines: Option<usize>,
    #[serde(default)]
    max_output_bytes: Option<usize>,
    #[serde(default)]
    on_overflow: Option<harnx_structure::overflow::OverflowMode>,
}

impl BashToolParams {
    fn overflow_mode(
        &self,
        script: bool,
    ) -> Result<harnx_structure::overflow::OverflowMode, String> {
        harnx_structure::overflow::OverflowMode::resolve(
            self.on_overflow,
            [self.head_lines.is_some(), self.tail_lines.is_some()].contains(&true),
            script,
        )
    }

    fn parse(arguments: Value) -> Result<Self, ToolError> {
        let params: BashToolParams = serde_json::from_value(arguments)
            .map_err(|error| ToolError::Recoverable(anyhow!("invalid bash arguments: {error}")))?;
        params
            .overflow_mode(false)
            .map_err(|message| ToolError::Recoverable(anyhow!(message)))?;
        Ok(params)
    }
}

#[async_trait]
impl ToolProvider for BashProvider {
    fn name(&self) -> &str {
        "bash-script"
    }

    fn has_tool(&self, tool_name: &str) -> bool {
        self.active && tool_name == BASH_TOOL_NAME
    }

    async fn call_tool(
        &self,
        tool_name: &str,
        arguments: Value,
        abort: &AbortSignal,
    ) -> Result<ToolProviderOutput, ToolError> {
        if !self.has_tool(tool_name) {
            return Err(ToolError::Recoverable(anyhow!(
                "provider does not handle tool '{tool_name}'"
            )));
        }
        let origin = harnx_core::tool::ToolCallOrigin::default();
        self.run_script(
            arguments,
            ScriptInvocation {
                tool_round: origin.tool_round,
                abort,
                progress: Arc::new(NoopProgress),
            },
        )
        .await
    }

    async fn call_tool_with_progress(
        &self,
        tool_name: &str,
        arguments: Value,
        origin: harnx_core::tool::ToolCallOrigin<'_>,
        abort: &AbortSignal,
        progress: Arc<dyn ToolProgress>,
    ) -> Result<ToolProviderOutput, ToolError> {
        if !self.has_tool(tool_name) {
            return Err(ToolError::Recoverable(anyhow!(
                "provider does not handle tool '{tool_name}'"
            )));
        }
        self.run_script(
            arguments,
            ScriptInvocation {
                tool_round: origin.tool_round,
                abort,
                progress,
            },
        )
        .await
    }

    /// A `bash` invocation is never re-run on worker loss: side effects may
    /// have already happened, and only the root call's payload is durable
    /// (there are no inner-call rows to rebuild from). When script mode owns
    /// `bash`, returning `Some` answers `interrupted` — a final observation
    /// the model can act on — and wins over NATS replay by provider order
    /// (this provider is first in `build_tool_providers`). Only when the
    /// provider is active: an inactive agent has no resolved `bash_tools`,
    /// so its bare `bash` name belongs to a tool-server-native tool and must
    /// keep normal NATS journal recovery (PR3 review F9).
    ///
    /// Known limitation, accepted for v1 (PR3 round-2 review R2/R3):
    /// `active` is evaluated at recovery time from the *current* config, not
    /// from provenance recorded when the call was made. If `bash_tools`
    /// changes (or the declaration cache is unpopulated) between crash and
    /// recovery, ownership can drift: a script-owned `bash` orphan then
    /// falls through to NATS replay (reply loss is impossible in-repo
    /// because no in-repo tool registers a rerunnable bare `bash`), and an
    /// external journaled `bash` can be answered `interrupted` if script
    /// mode activates in between — reply loss only, never a rerun. A proper
    /// fix needs a provenance marker on the journaled call.
    async fn replay_tool_call(
        &self,
        replay: ToolReplay<'_>,
        _abort: &AbortSignal,
    ) -> Result<Option<ToolProviderOutput>, ToolError> {
        if !self.active || replay.call.name != BASH_TOOL_NAME {
            return Ok(None);
        }
        let message = "bash script was interrupted: the worker restarted before results were \
persisted; the script was not resumed and its side effects may have happened";
        Ok(Some(ToolProviderOutput::new(json!({
            "status": "interrupted",
            "error": message,
            "content": [{"type": "text", "text": message}],
        }))))
    }
}

struct NoopProgress;

impl ToolProgress for NoopProgress {
    fn update(&self, _patch: harnx_core::tool::ToolUpdatePatch) {}
}

#[cfg(test)]
mod tests;
