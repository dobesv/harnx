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
