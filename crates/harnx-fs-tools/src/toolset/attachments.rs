//! Attachment access for the filesystem toolset.
use super::{spec, FsToolset};
use crate::server::{CreateAttachmentParams, CREATE_ATTACHMENT_DESCRIPTION};
use crate::{script_schema, tool_templates, AttachmentResolver};
use harnx_blob_store::FileAttachmentStore;
use harnx_toolset::ToolSpec;
use std::sync::Arc;

impl FsToolset {
    /// Use the same resolver for every dispatch through the shared filesystem server.
    pub fn with_attachment_resolver(mut self, resolver: Arc<dyn AttachmentResolver>) -> Self {
        self.server = self.server.with_attachment_resolver(resolver);
        self
    }

    /// Let `create_attachment` store files. Without a store it reports that
    /// attachment storage is unavailable.
    pub fn with_attachment_store(mut self, store: FileAttachmentStore) -> Self {
        self.server = self.server.with_attachment_store(store);
        self
    }

    pub fn attachment_resolver(&self) -> Option<&Arc<dyn AttachmentResolver>> {
        self.server.attachment_resolver()
    }
}

/// The host's default of 60 s would need 100 MiB, sent as 800 chunks that are
/// each acknowledged before the next, to average 1.7 MiB/s. Ten minutes allows
/// 0.75 s per chunk. A broker that stops answering fails the upload sooner.
const CREATE_ATTACHMENT_TIMEOUT_SECS: u64 = 600;

/// Not part of [`super::builtin_tool_specs`]: the Kubernetes gateway registers that
/// list and forwards each call to a pod, which has neither the caller's
/// session nor NATS.
pub(super) fn create_attachment_spec() -> ToolSpec {
    let mut spec = spec::<CreateAttachmentParams>(
        "create_attachment",
        CREATE_ATTACHMENT_DESCRIPTION,
        false,
        tool_templates::CREATE_ATTACHMENT_CALL,
    );
    spec.timeout_secs = Some(CREATE_ATTACHMENT_TIMEOUT_SECS);
    script_schema::create_attachment_tool(spec)
}
