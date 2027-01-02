use super::{
    format_size, internal_error, invalid_params, json, parse_arguments, validate_write_path,
    CreateAttachmentParams, FsServer, Map, Value, WriteAttachmentParams,
};
use crate::script_result::{script_result, ResultStyle};
use crate::AttachmentResolver;
use harnx_blob_store::file_attachment::{FileUpload, StoreFileError, StoredFile};
use harnx_blob_store::FileAttachmentStore;
use harnx_core::cid_url::{CidUrl, SessionRef};
use harnx_core::safety::WRITE_MAX_BYTES;
use harnx_toolset::SessionRef as CallerSession;
use rmcp::model::{CallToolResult, ContentBlock, ErrorData, Resource};
use std::sync::Arc;

impl FsServer {
    /// Configure attachment access for both native and direct MCP handlers.
    pub fn with_attachment_resolver(mut self, resolver: Arc<dyn AttachmentResolver>) -> Self {
        self.attachment_resolver = Some(resolver);
        self
    }

    /// None for servers without attachment access, including default MCP servers.
    pub fn attachment_resolver(&self) -> Option<&Arc<dyn AttachmentResolver>> {
        self.attachment_resolver.as_ref()
    }

    pub(crate) async fn write_attachment_impl(
        &self,
        params: WriteAttachmentParams,
        style: ResultStyle,
    ) -> Result<CallToolResult, ErrorData> {
        validate_write_path(&params.path, &self.allowlist).map_err(invalid_params)?;
        CidUrl::parse(&params.url)
            .map_err(|error| invalid_params(format!("Invalid attachment URL: {error:#}")))?;
        let resolver = self.attachment_resolver().ok_or_else(|| {
            internal_error(
                "Attachment resolution unavailable: no resolver configured for this filesystem server.",
            )
        })?;
        // Resolve before locking or creating directories so source failures leave disk untouched.
        let bytes = resolver
            .resolve(&params.url, WRITE_MAX_BYTES)
            .await
            .map_err(|error| internal_error(error.to_string()))?;
        self.write_bytes_at(&params.path, &bytes, None, style).await
    }
}

/// Where an agent saves command output before attaching it. The shell tool and
/// this server's file tools must both reach the directory, which depends on
/// where they run.
pub(crate) struct Staging {
    dir: &'static str,
    run_with: &'static str,
    troubleshooting: &'static str,
}

/// A fs server next to the agent's shell, with the bundled access rules.
pub(crate) const LOCAL_STAGING: Staging = Staging {
    dir: "~/.cache/harnx-attachment-staging",
    run_with: "With the bundled configs, run this with the host shell tool",
    troubleshooting: "If mkdir fails because ~/.cache doesn't exist, ask the user to create it outside the sandbox. ",
};

/// A Kubernetes sandbox. `/workspace` holds repository checkouts, and the
/// staging directory is outside all of them.
pub(crate) const SANDBOX_STAGING: Staging = Staging {
    dir: "/workspace/.harnx-attachment-staging",
    run_with: "Run this with the sandbox's shell tool",
    troubleshooting: "",
};

impl Staging {
    pub(crate) fn create_attachment_description(&self) -> String {
        let Self {
            dir,
            run_with,
            troubleshooting,
        } = self;
        format!(
            r#"Store the exact bytes of one file (up to 100 MiB) as an attachment of this session and return its cid: URL. Use it for any file you want to share, link from a plan or pass to a sub-agent, including binary files: the bytes never pass through the conversation. mime_type is optional and otherwise comes from the file name and contents. Files must be under a readable path.

To attach command output, save it to a file this server can read, attach that file, then delete it. {run_with}, such as bash_exec, replacing cmd:

```bash
set -o pipefail
mkdir -p {dir}
d=$(mktemp -d {dir}/XXXXXXXX) || exit
cmd | tee "$d/stdout.txt"; rc=$?
echo "$d/stdout.txt (exit $rc)"
exit "$rc"
```

{troubleshooting}Add 2>&1 before the pipe to include stderr. Attach the printed path, then delete that directory: nothing else cleans it up, and output may hold secrets."#
        )
    }
}

impl FsServer {
    /// Configure the storage `create_attachment` writes to.
    pub(crate) fn with_attachment_store(mut self, store: FileAttachmentStore) -> Self {
        self.attachment_store = Some(store);
        self
    }

    /// Bind this clone to the session a call came from. `create_attachment`
    /// reports a missing or malformed identity.
    pub(crate) fn with_invoking_session(mut self, session: Option<&CallerSession>) -> Self {
        self.invoking_session = session.map(|session| {
            SessionRef::new(session.agent.clone(), session.session_id.clone())
                .map_err(|error| format!("{error:#}"))
        });
        self
    }

    pub(super) async fn invoke_attachment_tool(
        &self,
        tool: &str,
        arguments: Option<Map<String, Value>>,
        style: ResultStyle,
    ) -> Result<CallToolResult, ErrorData> {
        match tool {
            "write_attachment" => {
                let params = parse_arguments::<WriteAttachmentParams>(arguments)?;
                self.write_attachment_impl(params, style).await
            }
            // The gateway does this for a sandbox pod, which has no session or
            // storage, so there it is an unknown tool like any other it
            // doesn't list.
            "create_attachment" if !self.sandbox_transport_enabled() => {
                let params = parse_arguments::<CreateAttachmentParams>(arguments)?;
                self.create_attachment_impl(params, style).await
            }
            _ => Err(invalid_params(format!("unknown tool: {tool}"))),
        }
    }

    async fn create_attachment_impl(
        &self,
        params: CreateAttachmentParams,
        style: ResultStyle,
    ) -> Result<CallToolResult, ErrorData> {
        let session = match &self.invoking_session {
            Some(Ok(session)) => session,
            Some(Err(error)) => {
                return Err(invalid_params(format!(
                    "create_attachment can't use the caller's session identity: {error}"
                )))
            }
            None => {
                return Err(invalid_params(
                    "create_attachment needs the caller's session identity, which direct MCP connections don't provide.",
                ))
            }
        };
        let store = self.attachment_store.as_ref().ok_or_else(|| {
            internal_error(
                "Attachment storage unavailable: this filesystem server has no NATS connection.",
            )
        })?;
        let bytes = self
            .read_regular_file(&params.path, WRITE_MAX_BYTES)
            .await?;
        let upload = FileUpload {
            path: params.path.into(),
            mime_type: params.mime_type,
            bytes,
        };
        let stored = store
            .store(session, upload)
            .await
            .map_err(|error| match error {
                StoreFileError::Storage(_) => internal_error(error.to_string()),
                _ => invalid_params(error.to_string()),
            })?;
        Ok(created_attachment_result(&stored, style))
    }
}

/// The reply to a successful `create_attachment`, wherever the bytes came from.
pub fn created_attachment_result(stored: &StoredFile, style: ResultStyle) -> CallToolResult {
    let url = stored.url.to_string();
    let message = format!("Created attachment: {url}");
    if style == ResultStyle::Script {
        let fields = json!({
            // The shell prints this verbatim, so it ends its own line.
            "message": format!("{message}\n"),
            "url": url,
            "mime_type": stored.mime_type,
            "size": stored.size,
        });
        return script_result(fields, message);
    }
    let link = Resource::new(url, "attachment").with_mime_type(stored.mime_type.clone());
    CallToolResult::success(vec![
        ContentBlock::text(format!(
            "{message} ({}, {})",
            stored.mime_type,
            format_size(stored.size)
        )),
        ContentBlock::resource_link(link),
    ])
}
