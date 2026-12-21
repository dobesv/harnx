// SPDX-License-Identifier: MIT OR Apache-2.0

//! `list_pull_request_watches` and `unwatch_pull_request`. Both only see watches of the
//! caller's current session incarnation: a record left by an earlier session under the
//! same id belongs to nobody and the poller deletes it.

use super::{
    fail,
    register::{no_credentials, open_pull},
    specs::UnwatchArgs,
    watch_target::{BranchRef, WatchTarget},
    Caller, ToolDeps, ToolResult,
};
use crate::{
    pr_ref::{PrArgs, PrRef},
    watch::ignoring_low_remaining_pauses,
};
use harnx_blob_store::pr_watches::{PrWatch, StoredPrWatch, WriteError};
use harnx_session_delivery::session_metadata;
use harnx_toolset::ToolInvokeError;
use serde_json::{json, Value};

const DELETE_ATTEMPTS: usize = 3;

/// Which of the caller's watches to remove.
enum Selection {
    All,
    One(PrRef),
    /// Watches of a branch, waiting or bound, matched without asking GitHub.
    Branch(BranchRef),
}

impl Selection {
    /// `All` for all=true, else the one target the arguments name, the same ways
    /// `watch_pull_request` accepts.
    fn from_args(args: &UnwatchArgs) -> Result<Self, ToolInvokeError> {
        let named = args.pr_url.is_some()
            || args.repo.is_some()
            || args.number.is_some()
            || args.branch.is_some()
            || args.head_owner.is_some()
            || args.base.is_some();
        match (args.all, named) {
            (true, false) => Ok(Self::All),
            (true, true) => Err(fail(
                "invalid_request: pass either all=true or one pull request, not both",
            )),
            (false, _) => {
                let pr = PrArgs {
                    pr_url: args.pr_url.as_deref(),
                    repo: args.repo.as_deref(),
                    number: args.number,
                    branch: args.branch.as_deref(),
                };
                let target =
                    WatchTarget::from_args(pr, args.head_owner.as_deref(), args.base.as_deref())?;
                Ok(match target {
                    WatchTarget::Pr(pr) => Self::One(pr),
                    WatchTarget::Branch(branch) => Self::Branch(branch),
                })
            }
        }
    }

    fn matches(&self, stored: &StoredPrWatch) -> bool {
        let watch = &stored.watch;
        match self {
            Self::All => true,
            Self::One(pr) => {
                watch.number == Some(pr.number)
                    && watch.owner.eq_ignore_ascii_case(&pr.owner)
                    && watch.repo.eq_ignore_ascii_case(&pr.repo)
            }
            Self::Branch(branch) => branch.matches(watch),
        }
    }

    fn label(&self) -> Option<String> {
        match self {
            Self::All => None,
            Self::One(pr) => Some(pr.label()),
            Self::Branch(branch) => Some(branch.label()),
        }
    }
}

fn unavailable(what: &str, error: &anyhow::Error) -> ToolInvokeError {
    fail(format!("unavailable: {what}: {error:#}"))
}

fn label(stored: &StoredPrWatch) -> String {
    watch_label(&stored.watch)
}

/// `owner/repo#number` for a bound watch, `owner/repo@head_owner:branch` for a branch
/// watch still waiting for its pull request.
pub(super) fn watch_label(watch: &PrWatch) -> String {
    match (watch.number, &watch.branch) {
        (Some(number), _) => format!("{}/{}#{number}", watch.owner, watch.repo),
        (None, Some(target)) => format!(
            "{}/{}@{}:{}",
            watch.owner, watch.repo, target.head_owner, target.branch
        ),
        (None, None) => format!("{}/{}", watch.owner, watch.repo),
    }
}

/// `watching` once a watch has its pull request, `waiting_for_pr` before.
pub(super) fn state(watch: &PrWatch) -> &'static str {
    if watch.is_waiting() {
        "waiting_for_pr"
    } else {
        "watching"
    }
}

/// Adds a branch watch's `branch`, `head_owner` and `base` to `entry`.
pub(super) fn add_branch(entry: &mut Value, watch: &PrWatch) {
    if let Some(target) = &watch.branch {
        entry["branch"] = json!(target.branch);
        entry["head_owner"] = json!(target.head_owner);
        entry["base"] = json!(target.base);
    }
}

fn describe(stored: &StoredPrWatch) -> Value {
    let watch = &stored.watch;
    let mut entry = json!({
        "status": state(watch),
        "pull_request": watch.number.map(|_| label(stored)),
        "pr_url": watch.pr_url,
        "branch": null,
        "head_owner": null,
        "base": null,
        "watching_since": watch.created_at,
        "expires_at": watch.expires_at,
        "last_activity_at": watch.last_activity_at,
        "next_poll_at": watch.next_poll_at,
        "delivery_pending": watch.pending.is_some(),
        "last_error": watch.last_error,
    });
    add_branch(&mut entry, watch);
    entry
}

impl ToolDeps {
    /// The caller's watches, ignoring records of an earlier session under the same id.
    async fn own_watches(&self, caller: &Caller) -> Result<Vec<StoredPrWatch>, ToolInvokeError> {
        let created_at = session_metadata(&self.jetstream, &caller.storage_key)
            .await
            .map_err(|e| unavailable("reading the session record", &e))?
            .map(|metadata| metadata.created_at);
        let watches = self
            .watches
            .list_for_session(&caller.storage_key)
            .await
            .map_err(|e| unavailable("listing watches", &e))?;
        Ok(watches
            .into_iter()
            .filter(|stored| Some(stored.watch.session_created_at) == created_at)
            .collect())
    }

    /// Delete one watch, rereading it when a concurrent poll changed it first.
    async fn remove(&self, stored: &StoredPrWatch) -> Result<(), ToolInvokeError> {
        let watch = &stored.watch;
        let mut revision = stored.revision;
        for _ in 0..DELETE_ATTEMPTS {
            let deleted = self.watches.delete_checked(watch, revision).await;
            match deleted {
                Ok(()) => return Ok(()),
                Err(WriteError::Conflict) => {}
                Err(WriteError::Unavailable(error)) => {
                    return Err(unavailable("removing the watch", &error))
                }
            }
            let current = self
                .watches
                .get(&watch.key())
                .await
                .map_err(|e| unavailable("rereading the watch", &e))?;
            match current {
                // The poller ended it, or the session re-registered as a new incarnation.
                None => return Ok(()),
                Some(current) if current.watch.session_created_at != watch.session_created_at => {
                    return Ok(())
                }
                Some(current) => revision = current.revision,
            }
        }
        Err(fail(
            "conflict: the watch kept changing while removing it; try again",
        ))
    }

    pub(super) async fn list(&self, caller: &Caller) -> ToolResult {
        let watches: Vec<Value> = self
            .own_watches(caller)
            .await?
            .iter()
            .map(describe)
            .collect();
        Ok(json!({ "watches": watches }))
    }

    pub(super) async fn unwatch(&self, caller: &Caller, args: UnwatchArgs) -> ToolResult {
        let mut selection = Selection::from_args(&args)?;
        let own = self.own_watches(caller).await?;
        if let Selection::Branch(branch) = &selection {
            // Nothing stored for the branch: it may be watched by its pull request.
            if !own.iter().any(|stored| branch.matches(&stored.watch)) {
                let github = self.github.as_ref().ok_or_else(no_credentials)?;
                let pr = ignoring_low_remaining_pauses(open_pull(github, branch)).await?;
                selection = Selection::One(pr);
            }
        }
        let mut removed = Vec::new();
        for stored in own {
            if !selection.matches(&stored) {
                continue;
            }
            self.remove(&stored).await?;
            removed.push(label(&stored));
        }
        if let (true, Some(target)) = (removed.is_empty(), selection.label()) {
            return Err(fail(format!(
                "not_watching: this session isn't watching {target}"
            )));
        }
        Ok(json!({ "removed": removed }))
    }
}
