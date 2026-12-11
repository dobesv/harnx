//! Retain successful, completely captured script output before offering navigation.
use super::{json, BashOutcome, Serialize, Value};
use crate::bash_inner::media::MediaStore;
use harnx_core::safety::sanitize_output_text;
use harnx_structure::overflow::{self, OverflowMode, OverflowOutline};

const MIN_PREVIEW_BYTES: usize = 1024;
const FALLBACK_BUDGET_DIVISORS: [usize; 3] = [2, 4, 8];
struct Retained {
    cid: String,
    path: String,
}

async fn retain(store: &dyn MediaStore, source: &str) -> Option<Retained> {
    let data_url = format!(
        "data:text/plain;base64,{}",
        harnx_core::crypto::base64_encode(source.as_bytes())
    );
    let retained = store.store(&data_url).await.ok()?;
    let path = harnx_script::fs_attachments::attachment_path(&retained.cid).ok()?;
    Some(Retained {
        cid: retained.cid,
        path: path.to_string_lossy().into_owned(),
    })
}

impl BashOutcome {
    // qual:allow(iosp) — Resolve policy before optional retention while preserving failure and capture-limit fallbacks.
    pub(super) async fn prepare_overflow(&mut self, store: Option<&dyn MediaStore>) {
        let mode = self
            .params
            .overflow_mode(self.full_payload)
            .unwrap_or(OverflowMode::HeadTail);
        if mode == OverflowMode::Error {
            self.prepare_strict();
            return;
        }
        if mode == OverflowMode::HeadTail {
            return;
        }
        let opts = self.truncate_opts();
        if ![self.status == "ok", self.exit_code == 0, !self.aborted].contains(&false) {
            if let Some(store) = store {
                self.prepare_previews(store).await;
            }
        }
        if mode == OverflowMode::Outline
            && self.prepared_payload.is_none()
            && (self.stdout_truncated
                || self.stderr_truncated
                || [&self.stdout, &self.stderr]
                    .iter()
                    .any(|source| overflow::exceeds(source, &opts)))
        {
            self.prepared_payload = Some(self.overflow_fallback());
        }
    }

    async fn prepare_previews(&mut self, store: &dyn MediaStore) {
        let prepared = [
            self.prepare_stream(0, store).await,
            self.prepare_stream(1, store).await,
        ];
        if let Some(value) = self.fit_pair(&prepared) {
            self.prepared_payload = Some(value);
            return;
        }
        let mut previews: [Option<String>; 2] = [None, None];
        for (i, prepared) in prepared.into_iter().enumerate() {
            let Some(prepared) = prepared else { continue };
            let candidate = prepared.outline;
            let retained = prepared.retained;
            let mut fitted = self.fit_preview(&candidate, i, &previews, &retained, None);
            if fitted.is_none() && previews[1 - i].is_none() {
                let Some(diagnostic) = self.compact_stream(1 - i, store).await else {
                    continue;
                };
                fitted = self.fit_preview(&candidate, i, &previews, &retained, Some(&diagnostic));
            }
            if let Some(fitted) = fitted {
                previews[i] = Some(fitted.text);
                self.prepared_payload = Some(fitted.value);
            }
        }
    }

    async fn prepare_stream(
        &self,
        i: usize,
        store: &dyn MediaStore,
    ) -> Option<RetainedOverflowStream> {
        let source = [&self.stdout, &self.stderr][i];
        let cut = [self.stdout_truncated, self.stderr_truncated][i];
        let opts = self.truncate_opts();
        if [
            cut,
            source.contains('\u{fffd}'),
            source.len() > harnx_structure::MAX_SOURCE_BYTES,
            opts.max_output_bytes < MIN_PREVIEW_BYTES,
        ]
        .contains(&true)
        {
            return None;
        }
        if !overflow::exceeds(source, &opts) {
            return None;
        }
        let outline = OverflowOutline::prepare(source, None).await?;
        let retained = retain(store, source).await?;
        Some(RetainedOverflowStream { outline, retained })
    }

    fn fit_pair(&self, streams: &[Option<RetainedOverflowStream>; 2]) -> Option<Value> {
        let first = streams[0].as_ref()?;
        let second = streams[1].as_ref()?;
        let minimum = second.outline.page(1)?;
        let text = self.preview_text(&minimum, 1, &second.retained);
        let previews = [None, Some(text)];
        let fitted = self.fit_preview(&first.outline, 0, &previews, &first.retained, None)?;
        let previews = [Some(fitted.text), None];
        Some(
            self.fit_preview(&second.outline, 1, &previews, &second.retained, None)
                .map(|fit| fit.value)
                .unwrap_or(fitted.value),
        )
    }

    async fn compact_stream(&self, i: usize, store: &dyn MediaStore) -> Option<String> {
        let source = [&self.stdout, &self.stderr][i];
        let name = ["stdout", "stderr"][i];
        let tail = overflow::diagnostic_tail(source);
        if [self.stdout_truncated, self.stderr_truncated][i] {
            return Some(format!(
                "{tail}\n[{name} captured preview only; discarded backend output is unavailable.]"
            ));
        }
        if source.contains('\u{fffd}') {
            return Some(format!(
                "{tail}\n[{name} captured lossy text; exact original bytes are unavailable.]"
            ));
        }
        if source.len() > harnx_structure::MAX_SOURCE_BYTES {
            return None;
        }
        if tail == sanitize_output_text(source) {
            return Some(tail);
        }
        let original = retain(store, source).await?;
        Some(diagnostic(source, name, &original))
    }

    // qual:allow(iosp) — Fit fallback payloads through the common renderer so status and capture-limit markers remain consistent.
    fn overflow_fallback(&self) -> Value {
        let budget = self.truncate_opts().max_output_bytes;
        let mut last = self.payload_with_streams(None, None, [false; 2]);
        add_notice(&mut last);
        if serde_json::to_vec(&last).is_ok_and(|bytes| bytes.len() <= budget) {
            return last;
        }
        for divisor in FALLBACK_BUDGET_DIVISORS {
            let opts = harnx_core::safety::TruncateOpts {
                max_output_bytes: budget / divisor,
                ..self.truncate_opts()
            };
            let stdout =
                Self::truncate_stream_with_opts(&self.stdout, self.stdout_truncated, opts.clone());
            let stderr = Self::truncate_stream_with_opts(&self.stderr, self.stderr_truncated, opts);
            last = self.payload_with_streams(Some(&stdout), Some(&stderr), [false; 2]);
            add_notice(&mut last);
            if serde_json::to_vec(&last).is_ok_and(|bytes| bytes.len() <= budget) {
                return last;
            }
        }
        let diagnostic = format!(
            "stdout diagnostic tail:\n{}\nstderr diagnostic tail:\n{}\nerror diagnostic tail:\n{}",
            overflow::diagnostic_tail(&self.stdout),
            overflow::diagnostic_tail(&self.stderr),
            overflow::diagnostic_tail(self.error.as_deref().unwrap_or_default())
        );
        let compact = self.minimal_overflow_payload(&diagnostic);
        if serde_json::to_vec(&compact).is_ok_and(|bytes| bytes.len() <= budget) {
            return compact;
        }
        overflow::fallback(budget, |notice| self.minimal_overflow_payload(notice))
    }

    fn minimal_overflow_payload(&self, notice: &str) -> Value {
        let mut text = format!(
            "[Outline unavailable; report details omitted to fit the output budget.]\n{notice}"
        );
        for note in self.image_notes() {
            text.push('\n');
            text.push_str(&note);
        }
        json!({
            "status": self.status,
            "exit_code": self.exit_code,
            "stdout_truncated": self.stdout_truncated || !self.stdout.is_empty(),
            "stderr_truncated": self.stderr_truncated || !self.stderr.is_empty(),
            "stdout_capture_truncated": self.stdout_truncated,
            "stderr_capture_truncated": self.stderr_truncated,
            "capture_limited": self.limit_hit.is_some(),
            "details_omitted": true,
            "content": [{"type":"text", "text":text}],
        })
    }

    fn fit_preview(
        &self,
        candidate: &OverflowOutline,
        i: usize,
        previews: &[Option<String>; 2],
        retained: &Retained,
        other: Option<&str>,
    ) -> Option<Fitted> {
        candidate.fit(self.truncate_opts().max_output_bytes, |page| {
            let text = self.preview_text(page, i, retained);
            let mut proposed = previews.clone();
            proposed[i] = Some(text.clone());
            let outlined = [proposed[0].is_some(), proposed[1].is_some()];
            if let Some(other) = other {
                proposed[1 - i] = Some(other.into());
            }
            Fitted {
                value: self.payload_with_streams(
                    proposed[0].as_deref(),
                    proposed[1].as_deref(),
                    outlined,
                ),
                text,
            }
        })
    }
    fn preview_text(
        &self,
        page: &harnx_structure::navigation::NavigationPage,
        i: usize,
        retained: &Retained,
    ) -> String {
        let common = json!({"url":retained.cid,"language":page.fields["language"]});
        let mut text = overflow::text(page, "attachment_read (when available)", &common);
        text.push_str(&format!("\nRetained original in Bash: {}. Extract the listed byte ranges with Python binary file reads if attachment_read is unavailable.",serde_json::to_string(&retained.path).unwrap_or_default()));
        if i == 1 {
            text.push_str(&format!(
                "\nError/diagnostic tail:\n{}",
                overflow::diagnostic_tail(&self.stderr)
            ));
        }
        text
    }
}

fn diagnostic(source: &str, stream: &str, retained: &Retained) -> String {
    let mut text = overflow::diagnostic_tail(source);
    if text != sanitize_output_text(source) {
        text.push_str(&format!("\n[{stream} preview truncated; original retained at Bash path {} or attachment_read {}]",serde_json::to_string(&retained.path).unwrap_or_default(),json!({"url":retained.cid,"byte_offset":0})));
    }
    text
}

fn add_notice(payload: &mut Value) {
    if let Some(text) = payload["content"][0]["text"].as_str() {
        payload["content"][0]["text"] =
            format!("[Outline unavailable; using ordinary truncation.]\n{text}").into();
    }
}

struct RetainedOverflowStream {
    outline: OverflowOutline,
    retained: Retained,
}

#[derive(Serialize)]
#[serde(transparent)]
struct Fitted {
    value: Value,
    #[serde(skip)]
    text: String,
}

mod strict;

#[cfg(test)]
mod tests;
