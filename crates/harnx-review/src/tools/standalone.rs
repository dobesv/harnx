// SPDX-License-Identifier: MIT OR Apache-2.0

//! The tools for one MCP client that no harnx worker hosts. Nothing can prompt such a session, so
//! a link comes with the command that waits for its feedback.

use super::{
    caller::Caller,
    host::{machine_principal, SessionHost},
};
use crate::{
    access::AccessMode,
    error::{Error, Result},
    model::ReviewTarget,
    plan_source::{FilePlans, PlanRoots, PlanSource, PlanSourceError, PlanUrl},
    reviews::{
        agent_view::agent_view, bucket::files::FileStore, cursor::cursor, model::ReviewVersion,
        registrations::Route, ReviewStore,
    },
    wait::{checked_paths, try_command_line, WaitArgs, DEFAULT_TIMEOUT_SECONDS},
    Service,
};
use anyhow::Context;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use harnx_toolset::{ToolInvocationContext, ToolInvokeError};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
    time::Duration,
};
use url::Url;

/// The cluster its registration rows record.
const CLUSTER: &str = "standalone";
const UNNAMED_CLIENT: &str = "mcp";
const MAX_AGENT_CHARS: usize = 64;

/// One agent session talking to this process over MCP. A client that restarts in the same
/// directory is the same session, so it keeps its links.
pub struct StandaloneHost {
    cwd: PathBuf,
    client: OnceLock<String>,
}

impl StandaloneHost {
    /// `cwd` is canonicalized; relative plan paths resolve against it.
    pub fn new(cwd: &Path) -> anyhow::Result<Arc<Self>> {
        let cwd = cwd
            .canonicalize()
            .with_context(|| format!("working directory {}", cwd.display()))?;
        Ok(Arc::new(Self {
            cwd,
            client: OnceLock::new(),
        }))
    }

    /// The MCP client's name. A blank name is ignored, and so is any after the first: links
    /// belong to the name they were made under. A tool call before it is set names the client
    /// `mcp` for good.
    pub fn set_client(&self, name: &str) {
        if !name.trim().is_empty() {
            self.client.get_or_init(|| name.to_owned());
        }
    }

    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    fn client(&self) -> &str {
        self.client.get_or_init(|| UNNAMED_CLIENT.to_owned())
    }

    /// Identifies the client and directory across restarts, as 64 lowercase hex characters.
    fn storage_key(&self) -> String {
        let mut digest = Sha256::new();
        digest.update("harnx-review standalone\0");
        digest.update(self.client());
        digest.update("\0");
        digest.update(self.cwd.as_os_str().as_encoded_bytes());
        digest
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }
}

#[async_trait]
impl SessionHost for StandaloneHost {
    /// The one session of this process, whatever the context says.
    fn caller(&self, _: &ToolInvocationContext) -> std::result::Result<Caller, ToolInvokeError> {
        let agent = self
            .client()
            .chars()
            .map(|c| match c {
                c if c.is_ascii_alphanumeric() || "_.-".contains(c) => c,
                _ => '-',
            })
            .take(MAX_AGENT_CHARS)
            .collect();
        Ok(Caller {
            storage_key: self.storage_key(),
            session_id: std::process::id().to_string(),
            agent: Some(agent),
        })
    }

    async fn route(&self, _: &Caller) -> Result<(String, Route)> {
        Ok((CLUSTER.to_owned(), Route::Wait))
    }

    /// The same for every process, so that a restarted server keeps its links.
    async fn incarnation(&self, _: &str) -> Result<Option<DateTime<Utc>>> {
        Ok(Some(DateTime::UNIX_EPOCH))
    }

    /// `<client>.<process id>`
    fn principal(&self, caller: &Caller) -> String {
        let agent = caller.agent.as_deref().unwrap_or(UNNAMED_CLIENT);
        machine_principal(&format!("{agent}.{}", caller.session_id))
    }
}

/// What `reviews_link` needs to build a `wait` command.
pub struct WaitLinks {
    pub exe: PathBuf,
    pub store_dir: PathBuf,
    pub url_base: Url,
    pub retention: Duration,
    pub max_file_bytes: usize,
}

impl WaitLinks {
    /// The same links with an absolute store directory. Fails if a path isn't UTF-8, since the
    /// command would then name a different one.
    pub(super) fn checked(self) -> anyhow::Result<Self> {
        let (_, store_dir) = checked_paths(&self.exe, &self.store_dir)?;
        Ok(Self {
            store_dir: store_dir.into(),
            ..self
        })
    }

    /// Adds to a link `result` what the client needs to wait for feedback. If the review already
    /// has some, the command returns it at once: the session may not have seen it.
    pub(super) fn add_to(
        &self,
        result: &mut Value,
        target: &ReviewTarget,
        review: &ReviewVersion,
    ) -> Result<()> {
        let cursor = cursor(&review.review);
        let submitted = !agent_view(&review.review).reviewers.is_empty();
        let args = self.args(target, (!submitted).then(|| cursor.clone()));
        // The paths were checked when the tools were opened.
        let (vector, command) = try_command_line(&self.exe, &args).map_err(|error| {
            eprintln!("harnx-review could not build a wait command: {error:#}");
            Error::internal()
        })?;
        result["cursor"] = json!(cursor);
        result["wait_command"] = json!(command);
        result["wait_args"] = json!(vector);
        Ok(())
    }

    /// Arguments that wait for feedback on `target` other than what the `since` cursor covers.
    fn args(&self, target: &ReviewTarget, since: Option<String>) -> WaitArgs {
        let (repo_id, head_sha, plan_url) = match target {
            ReviewTarget::Commit { repo_id, head_sha } => {
                (Some(*repo_id), Some(head_sha.clone()), None)
            }
            ReviewTarget::Plan { plan_url } => (None, None, Some(plan_url.clone())),
            // Never linked.
            _ => (None, None, None),
        };
        WaitArgs {
            store_dir: self.store_dir.clone(),
            url_base: self.url_base.clone(),
            repo_id,
            head_sha,
            plan_url,
            since,
            timeout_seconds: DEFAULT_TIMEOUT_SECONDS,
            retention_seconds: self.retention.as_secs(),
            max_file_bytes: self.max_file_bytes,
        }
    }
}

pub struct StandaloneDeps {
    pub service: Arc<Service>,
    pub store: Arc<ReviewStore>,
    pub files: Arc<FileStore>,
    pub access: AccessMode,
    pub plans: Arc<dyn PlanSource>,
    pub file_plans: Arc<FilePlans>,
    pub plan_roots: PlanRoots,
    pub host: Arc<StandaloneHost>,
    pub waits: WaitLinks,
}

/// What [`ReviewTools`](super::ReviewTools) does only for a standalone session.
pub(super) struct Standalone {
    pub host: Arc<StandaloneHost>,
    pub file_plans: Arc<FilePlans>,
    pub plan_roots: PlanRoots,
    pub waits: WaitLinks,
}

impl Standalone {
    /// Registers the plan made up of `paths`.
    pub async fn register(
        &self,
        paths: &[PathBuf],
    ) -> std::result::Result<PlanUrl, PlanSourceError> {
        self.file_plans
            .register(self.host.cwd(), paths, &self.plan_roots)
            .await
    }

    /// Keeps the plan of a plan review registered while the review is in use.
    pub async fn renew(&self, target: &ReviewTarget) {
        if let ReviewTarget::Plan { plan_url } = target {
            if let Ok(plan) = PlanUrl::parse(plan_url) {
                self.file_plans.renew(plan.as_cid()).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caller(client: Option<&str>, cwd: &Path) -> (Arc<StandaloneHost>, Caller) {
        let host = StandaloneHost::new(cwd).unwrap();
        if let Some(client) = client {
            host.set_client(client);
        }
        let caller = host.caller(&ToolInvocationContext::default());
        (host, caller.ok().unwrap())
    }

    fn key(client: &str, cwd: &Path) -> String {
        caller(Some(client), cwd).1.storage_key
    }

    #[test]
    fn the_same_client_and_directory_are_the_same_session() {
        let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (one, two) = (one.path(), two.path());
        assert_eq!(key("a", one), key("a", one));
        assert_eq!(key("a", one), key("a", &one.join(".")));
        assert_ne!(key("a", one), key("b", one));
        assert_ne!(key("a", one), key("a", two));
    }

    #[test]
    fn the_key_is_a_valid_storage_key() {
        let key = key("Claude Code/2", &std::env::temp_dir());
        assert_eq!(key.len(), 64);
        assert!(key.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
    }

    #[test]
    fn the_client_name_is_sanitized() {
        let (host, caller) = caller(Some("Claude Code/2"), &std::env::temp_dir());
        assert_eq!(caller.agent.as_deref(), Some("Claude-Code-2"));
        let principal = format!("Claude-Code-2.{}", std::process::id());
        assert_eq!(host.principal(&caller), principal);
        let (_, caller) = self::caller(Some(&"é".repeat(100)), &std::env::temp_dir());
        assert_eq!(caller.agent, Some("-".repeat(64)));
    }

    /// A link made before would no longer be found.
    #[test]
    fn a_name_after_the_first_call_is_ignored() {
        let (host, unnamed) = caller(None, &std::env::temp_dir());
        host.set_client("late");
        let after = host.caller(&ToolInvocationContext::default()).ok().unwrap();
        assert_eq!(after.storage_key, unnamed.storage_key);
    }

    #[test]
    fn an_unnamed_client_is_mcp() {
        for client in [None, Some(" ")] {
            let (_, caller) = caller(client, &std::env::temp_dir());
            assert_eq!(caller.agent.as_deref(), Some("mcp"));
        }
    }
}
