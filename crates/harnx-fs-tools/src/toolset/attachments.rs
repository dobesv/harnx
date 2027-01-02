//! Attachment access for the filesystem toolset.
use super::{spec, FsToolset};
use crate::server::{
    CreateAttachmentParams, ReadBytesParams, Staging, WriteBytesParams, LOCAL_STAGING,
    READ_BYTES_DESCRIPTION, SANDBOX_STAGING, WRITE_BYTES_DESCRIPTION,
};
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

/// Not part of [`super::builtin_tool_specs`], which the Kubernetes gateway
/// forwards to pods as they are: a pod has neither the caller's session nor
/// NATS, so the gateway handles this tool itself.
pub(super) fn create_attachment_spec() -> ToolSpec {
    create_attachment_spec_for(&LOCAL_STAGING)
}

/// `create_attachment` as the Kubernetes gateway offers it: the same contract,
/// with a staging directory that exists in a sandbox.
pub fn sandbox_create_attachment_spec() -> ToolSpec {
    create_attachment_spec_for(&SANDBOX_STAGING)
}

fn create_attachment_spec_for(staging: &Staging) -> ToolSpec {
    let mut spec = spec::<CreateAttachmentParams>(
        "create_attachment",
        &staging.create_attachment_description(),
        false,
        tool_templates::CREATE_ATTACHMENT_CALL,
    );
    spec.timeout_secs = Some(CREATE_ATTACHMENT_TIMEOUT_SECS);
    script_schema::create_attachment_tool(spec)
}

/// Tools only the sandbox gateway calls. Agents never see them, so they stay out
/// of [`super::builtin_tool_specs`].
pub(super) fn sandbox_transport_specs() -> [ToolSpec; 2] {
    [
        spec::<WriteBytesParams>(
            "write_bytes",
            WRITE_BYTES_DESCRIPTION,
            false,
            tool_templates::WRITE_BYTES_CALL,
        ),
        spec::<ReadBytesParams>(
            "read_bytes",
            READ_BYTES_DESCRIPTION,
            true,
            tool_templates::READ_BYTES_CALL,
        ),
    ]
}
