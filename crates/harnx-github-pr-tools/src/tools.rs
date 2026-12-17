// SPDX-License-Identifier: MIT OR Apache-2.0

//! The `github_pr` toolset: watching pull requests (`watch_pull_request`,
//! `unwatch_pull_request`, `list_pull_request_watches`) and reading them
//! (`get_pull_request`, `list_pull_request_files`, `get_pull_request_diff`,
//! `get_pull_request_checks`, `list_pull_request_comments`), and reading its artifacts
//! (`list_pull_request_artifacts`, `get_pull_request_artifact`,
//! `read_pull_request_artifact_attachment`), and changing it (`update_pull_request`,
//! `comment_on_pull_request`, `publish_pull_request_artifact`). Every call acts for the harnx session the
//! worker attested; without one (MCP modes, plain `invoke`) the tools refuse.

mod artifacts;
pub mod download;
mod manage;
pub mod output;
mod pr_write;
mod read;
mod register;
mod rest;
pub mod specs;
mod watch_target;

use crate::{
    config::WatchSettings,
    watch::{Clock, Fetcher, RateLimitPolicy},
};
use async_trait::async_trait;
use download::GithubWeb;
use harnx_blob_store::pr_watches::PrWatches;
use harnx_github::Github;
use harnx_toolset::{ToolInvocation, ToolInvocationContext, ToolInvokeError, ToolSpec, Toolset};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub const TOOLSET_NAME: &str = "github_pr";
pub const DEFAULT_MCP_HTTP_PORT: u16 = 3012;
pub const SESSION_CLUSTER_ENV: &str = "HARNX_GITHUB_PR_SESSION_CLUSTER";

const MAX_ID_BYTES: usize = 128;

/// The GitHub client and the fetcher/policy shared with the poller.
#[derive(Clone)]
pub struct GithubAccess {
    pub github: Arc<Github>,
    pub fetcher: Arc<Fetcher>,
    pub policy: Arc<RateLimitPolicy>,
}

/// What the tools need when served over NATS.
pub struct ToolDeps {
    pub watches: PrWatches,
    pub jetstream: async_nats::jetstream::Context,
    /// `None` when no GitHub credentials are configured.
    pub github: Option<GithubAccess>,
    pub clock: Arc<dyn Clock>,
    pub settings: WatchSettings,
    /// The cluster prompts reach cloud sessions through (`--session-cluster`).
    pub session_cluster: Option<String>,
    /// The GitHub web origin and attachment downloads.
    pub web: GithubWeb,
}

pub struct GithubPrTools {
    /// `None` without NATS (MCP modes, `--list-tools`): every call is refused.
    deps: Option<Arc<ToolDeps>>,
}

impl GithubPrTools {
    pub fn new(deps: Option<ToolDeps>) -> Self {
        Self {
            deps: deps.map(Arc::new),
        }
    }
}

/// The session a call acts for.
struct Caller {
    storage_key: String,
    session_id: String,
    agent: Option<String>,
}

type ToolResult = std::result::Result<Value, ToolInvokeError>;

pub(crate) fn fail(message: impl Into<String>) -> ToolInvokeError {
    ToolInvokeError::Recoverable(message.into())
}

fn unattested() -> ToolInvokeError {
    fail("session_unattested: the github_pr tools require a harnx session; call them from a harnx agent turn served over NATS")
}

fn valid_storage_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= MAX_ID_BYTES
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn attested(context: &ToolInvocationContext) -> std::result::Result<Caller, ToolInvokeError> {
    let storage_key = context
        .invoking_session_id
        .as_deref()
        .filter(|k| valid_storage_key(k));
    match (storage_key, &context.invoking_session) {
        (Some(storage_key), Some(session)) => Ok(Caller {
            storage_key: storage_key.to_owned(),
            session_id: session.session_id.clone(),
            agent: session.agent.clone(),
        }),
        _ => Err(unattested()),
    }
}

fn parse<T: DeserializeOwned>(args: Value) -> std::result::Result<T, ToolInvokeError> {
    let args = if args.is_null() {
        Value::Object(Default::default())
    } else {
        args
    };
    serde_json::from_value(args).map_err(|error| fail(format!("invalid_request: {error}")))
}

#[async_trait]
impl Toolset for GithubPrTools {
    fn name(&self) -> &str {
        TOOLSET_NAME
    }

    fn default_mcp_http_port(&self) -> u16 {
        DEFAULT_MCP_HTTP_PORT
    }

    fn tools(&self) -> Vec<ToolSpec> {
        specs::all()
    }

    async fn invoke(&self, _tool: &str, _args: Value, _cancel: CancellationToken) -> ToolResult {
        Err(unattested())
    }

    // qual:allow(complexity, max_cyclomatic=14) reason: "flat dispatch table: one arm per tool."
    async fn invoke_with_context(&self, invocation: ToolInvocation) -> ToolResult {
        let caller = attested(&invocation.context)?;
        let deps = self.deps.as_deref().ok_or_else(unattested)?;
        match invocation.tool.as_str() {
            specs::WATCH => deps.watch(caller, parse(invocation.args)?).await,
            specs::UNWATCH => deps.unwatch(&caller, parse(invocation.args)?).await,
            specs::LIST => {
                parse::<specs::ListArgs>(invocation.args)?;
                deps.list(&caller).await
            }
            specs::GET => deps.get_pull_request(parse(invocation.args)?).await,
            specs::FILES => deps.list_files(parse(invocation.args)?).await,
            specs::DIFF => deps.get_diff(parse(invocation.args)?).await,
            specs::CHECKS => deps.get_checks(parse(invocation.args)?).await,
            specs::COMMENTS => deps.list_comments(parse(invocation.args)?).await,
            specs::LIST_ARTIFACTS => deps.list_artifacts(parse(invocation.args)?).await,
            specs::GET_ARTIFACT => deps.get_artifact(parse(invocation.args)?).await,
            specs::READ_ATTACHMENT => deps.read_attachment(&caller, parse(invocation.args)?).await,
            specs::UPDATE => deps.update_pull_request(parse(invocation.args)?).await,
            specs::COMMENT => deps.comment_on_pull_request(parse(invocation.args)?).await,
            specs::PUBLISH_ARTIFACT => deps.publish_artifact(parse(invocation.args)?).await,
            other => Err(fail(format!("unknown github_pr tool: {other}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use harnx_toolset::SessionRef;

    fn context(key: Option<&str>, session: bool) -> ToolInvocationContext {
        ToolInvocationContext {
            invoking_session_id: key.map(str::to_owned),
            invoking_session: session.then(|| SessionRef {
                agent: Some("pantheon/atlas".into()),
                session_id: "s1".into(),
            }),
            ..Default::default()
        }
    }

    #[test]
    fn attestation_needs_a_valid_key_and_a_session() {
        assert!(attested(&context(Some("abc_1-2"), true)).is_ok());
        for bad in [
            context(None, true),
            context(Some("abc"), false),
            context(Some(""), true),
            context(Some("a/b"), true),
        ] {
            let Err(ToolInvokeError::Recoverable(message)) = attested(&bad) else {
                panic!("expected a recoverable error");
            };
            assert!(message.starts_with("session_unattested:"), "{message}");
            assert!(message.contains("require a harnx session"), "{message}");
        }
    }

    #[tokio::test]
    async fn plain_invoke_and_no_nats_are_refused() {
        let tools = GithubPrTools::new(None);
        let error = tools
            .invoke(specs::LIST, Value::Null, CancellationToken::new())
            .await
            .unwrap_err();
        assert!(
            matches!(error, ToolInvokeError::Recoverable(m) if m.starts_with("session_unattested"))
        );
        let error = tools
            .invoke_with_context(ToolInvocation {
                tool: specs::LIST.into(),
                args: Value::Null,
                context: context(Some("abc"), true),
                cancel: CancellationToken::new(),
            })
            .await
            .unwrap_err();
        assert!(
            matches!(error, ToolInvokeError::Recoverable(m) if m.starts_with("session_unattested"))
        );
    }
}
