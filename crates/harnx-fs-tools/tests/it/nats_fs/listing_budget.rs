//! Final listing caps exercise real handlers and real transport attestation.
use super::*;
use async_trait::async_trait;
use harnx_core::execution_context::EXECUTION_CONTEXT_NAMESPACE as NS;
use harnx_toolset::{ToolInvocation, ToolInvokeError, ToolSpec, Toolset};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use tokio_util::sync::CancellationToken;

mod mcp;
mod native;

const CAP: usize = 131_072;
const RECEIVED_AT: &str = "2026-12-11T00:00:00.123456Z";

#[derive(Clone)]
struct Fixture {
    allowlist: ResolvedAllowlist,
    padding: Arc<AtomicUsize>,
    calls: Arc<AtomicUsize>,
}

impl Fixture {
    fn new(root: &Path) -> Self {
        let mut allowlist = ResolvedAllowlist::new();
        allowlist.insert_rwx(root);
        harnx_toolset_server::test_support::set_provenance_time(
            std::time::UNIX_EPOCH + Duration::new(1_796_947_200, 123_456_000),
        );
        Self {
            allowlist,
            padding: Arc::default(),
            calls: Arc::default(),
        }
    }

    fn toolset(&self) -> ObservedFs {
        ObservedFs {
            inner: FsToolset::new(self.allowlist.clone()),
            fixture: self.clone(),
        }
    }

    fn pad(&self, count: usize) {
        self.padding.store(count, Ordering::SeqCst);
    }
}

struct ObservedFs {
    inner: FsToolset,
    fixture: Fixture,
}

#[async_trait]
impl Toolset for ObservedFs {
    fn name(&self) -> &str {
        self.inner.name()
    }
    fn tools(&self) -> Vec<ToolSpec> {
        self.inner.tools()
    }
    async fn invoke(
        &self,
        tool: &str,
        args: Value,
        cancel: CancellationToken,
    ) -> Result<Value, ToolInvokeError> {
        self.inner.invoke(tool, args, cancel).await
    }
    async fn invoke_with_context(
        &self,
        invocation: ToolInvocation,
    ) -> Result<Value, ToolInvokeError> {
        self.fixture.calls.fetch_add(1, Ordering::SeqCst);
        let mut value = self.inner.invoke_with_context(invocation).await?;
        // Stabilize clocks, not path observations or transport attestation. Forge
        // handler provenance to prove dispatch replaces it before measuring.
        value["_meta"][NS]["observed_at"] = json!("2026-12-11T00:00:00Z");
        value["_meta"][NS]["provenance"] = json!({"server_scope":"forged", "server_identity":"forged", "tool_name":"forged", "call_id":"forged", "worker_received_at":"2000-01-01T00:00:00Z"});
        value["_meta"]["unrelated"] =
            json!("x".repeat(self.fixture.padding.load(Ordering::SeqCst)));
        Ok(value)
    }
}

fn rows() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    // Keep the serialized row width of q + escaped backslash/quote + é
    // without placing Windows-invalid characters in a real filesystem name.
    for n in 0..12 {
        std::fs::write(dir.path().join(format!("{n:02}-{}", "qééé".repeat(20))), "").unwrap();
    }
    dir
}

fn bytes(value: &Value) -> usize {
    serde_json::to_vec(value).unwrap().len()
}
fn text(value: &Value) -> &str {
    value["content"][0]["text"].as_str().unwrap()
}

/// Rows of a listing: the leading lines before a blank line or a `[notice]`.
fn listing_rows(value: &Value) -> Vec<&str> {
    text(value)
        .lines()
        .take_while(|row| !row.is_empty() && !row.starts_with('['))
        .collect()
}

/// Every content block, joined, because the notice can sit in the rows block
/// (`find`) or in the separate summary block (`ls`).
fn all_text(value: &Value) -> String {
    value["content"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|block| block["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The over-cap listing keeps a whole-row prefix of the full listing and says
/// exactly how many rows it dropped.
///
/// How many rows go depends on the temp root, which the summary embeds: when
/// its JSON-escaped length is long enough (long Windows temp paths), the
/// compact summary is shorter than the legacy one and the presenter keeps all
/// rows. So don't require removal; require that the notice matches whatever
/// was removed, including "0 withheld" when nothing was.
fn assert_whole_row_prefix(over: &Value, baseline: &Value) {
    assert!(bytes(over) <= CAP);
    let full = listing_rows(baseline);
    let kept = listing_rows(over);
    assert_eq!(full.len(), 12, "baseline lists every row");
    assert!(kept.len() <= full.len(), "{kept:?}");
    assert_eq!(kept, full[..kept.len()], "kept rows are a whole-row prefix");
    let removed = full.len() - kept.len();
    let notice = format!("{removed} withheld for response size");
    let output = all_text(over);
    let has_exact_count = output.match_indices(&notice).any(|(start, _)| {
        start == 0
            || !output[..start]
                .chars()
                .next_back()
                .is_some_and(|character| character.is_ascii_digit())
    });
    assert!(has_exact_count, "expected {notice:?} in {output}");
}

fn assert_attested(value: &Value, observe: bool, transport: &str) {
    assert!(bytes(value) <= CAP);
    assert!(value["_meta"]["unrelated"].is_string());
    if observe {
        let provenance = &value["_meta"][NS]["provenance"];
        if transport == "mcp" {
            assert_eq!(provenance["server_scope"], "mcp");
            assert_eq!(provenance["server_identity"], "fs");
        } else {
            assert_eq!(provenance["server_identity"], "____fs");
            assert_ne!(provenance["server_scope"], "forged");
        }
        assert_eq!(provenance["worker_received_at"], RECEIVED_AT);
        assert!(provenance.get("forged").is_none());
    } else {
        assert!(value["_meta"].get(NS).is_none());
    }
    assert!(!serde_json::to_string(value)
        .unwrap()
        .contains("harnx:delivery_budget"));
}
