//! Output policy for dispatch results: results that fit every reply shape
//! pass through; the rest become text previews, retained when possible.

use harnx_core::cid_url::SessionRef;
use harnx_toolset::ToolInvokeError;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::identity::InvocationIdentity;
use super::limits::{fits_every_projection, pretty_text};
use super::Dispatcher;

impl Dispatcher {
    /// Run the operation once, then bound its result for every caller.
    pub(super) async fn run(
        &self,
        tool: &str,
        args: Value,
        cancel: CancellationToken,
        identity: InvocationIdentity,
        session: Option<&SessionRef>,
    ) -> Result<Value, ToolInvokeError> {
        let result = self.execute(tool, args, cancel, identity).await?;
        Ok(self.bound(tool, result, session).await)
    }

    /// Keep oversized results as attachments of the invoking session in this
    /// JetStream's attachment store. Without storage, or for calls without a
    /// trusted session, oversized results get a preview only.
    pub fn with_result_storage(
        mut self,
        jetstream: async_nats::jetstream::Context,
        replicas: usize,
    ) -> Self {
        self.results = std::mem::take(&mut self.results).with_storage(jetstream, replicas);
        self
    }

    /// `result` unchanged when every reply shape fits the tool's cap;
    /// otherwise a text-only preview of its pretty JSON, which is retained
    /// when the call has a session and storage.
    pub(super) async fn bound(
        &self,
        tool: &str,
        result: Value,
        session: Option<&SessionRef>,
    ) -> Value {
        let max_bytes = self.results.policies().for_tool(tool).max_bytes;
        let pretty = pretty_text(&result);
        if fits_every_projection(&result, &pretty, max_bytes) {
            return result;
        }
        self.results
            .preview_tool_text(tool, &pretty, Some("application/json"), session)
            .await
    }
}

/// The attachment owner for oversized results. A session that can't name an
/// owner only loses retention; the call itself still runs. No warning: the
/// parse error quotes the caller-supplied id, which must stay out of logs
/// (the identity-header path already warns value-free about bad ids).
pub(super) fn owning_session(context: &harnx_toolset::ToolInvocationContext) -> Option<SessionRef> {
    let session = context.invoking_session.as_ref()?;
    SessionRef::new(
        session.agent.clone().filter(|agent| !agent.is_empty()),
        session.session_id.clone(),
    )
    .ok()
}
