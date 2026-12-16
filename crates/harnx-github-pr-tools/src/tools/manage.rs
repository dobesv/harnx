// SPDX-License-Identifier: MIT OR Apache-2.0

//! `list_pull_request_watches` and `unwatch_pull_request`. Both only see watches of the
//! caller's current session incarnation: a record left by an earlier session under the
//! same id belongs to nobody and the poller deletes it.

use super::{
    fail,
    register::{no_credentials, pr_error, resolve},
    specs::UnwatchArgs,
    Caller, ToolDeps, ToolResult,
};
use crate::{
    pr_ref::{PrArgs, PrRef, PrTarget},
    watch::ignoring_low_remaining_pauses,
};
use harnx_blob_store::pr_watches::{StoredPrWatch, WriteError};
use harnx_session_delivery::session_metadata;
use harnx_toolset::ToolInvokeError;
use serde_json::{json, Value};

const DELETE_ATTEMPTS: usize = 3;

/// Which of the caller's watches to remove.
enum Selection {
    All,
    One(PrRef),
}

impl Selection {
    /// `None` for all=true, else the one target the arguments name, the same ways
    /// `watch_pull_request` accepts.
    fn target(args: &UnwatchArgs) -> Result<Option<PrTarget>, ToolInvokeError> {
        let named = args.pr_url.is_some()
            || args.repo.is_some()
            || args.number.is_some()
            || args.branch.is_some();
        match (args.all, named) {
            (true, false) => Ok(None),
            (true, true) => Err(fail(
                "invalid_request: pass either all=true or one pull request, not both",
            )),
            (false, _) => PrTarget::from_args(PrArgs {
                pr_url: args.pr_url.as_deref(),
                repo: args.repo.as_deref(),
                number: args.number,
                branch: args.branch.as_deref(),
            })
            .map(Some)
            .map_err(pr_error),
        }
    }

    fn matches(&self, stored: &StoredPrWatch) -> bool {
        match self {
            Self::All => true,
            Self::One(pr) => {
                let watch = &stored.watch;
                watch.number == pr.number
                    && watch.owner.eq_ignore_ascii_case(&pr.owner)
                    && watch.repo.eq_ignore_ascii_case(&pr.repo)
            }
        }
    }
}

fn unavailable(what: &str, error: &anyhow::Error) -> ToolInvokeError {
    fail(format!("unavailable: {what}: {error:#}"))
}

fn label(stored: &StoredPrWatch) -> String {
    let watch = &stored.watch;
    format!("{}/{}#{}", watch.owner, watch.repo, watch.number)
}

fn describe(stored: &StoredPrWatch) -> Value {
    let watch = &stored.watch;
    json!({
        "pull_request": label(stored),
        "pr_url": watch.pr_url,
        "watching_since": watch.created_at,
        "expires_at": watch.expires_at,
        "last_activity_at": watch.last_activity_at,
        "next_poll_at": watch.next_poll_at,
        "delivery_pending": watch.pending.is_some(),
        "last_error": watch.last_error,
    })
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
            let deleted = self
                .watches
                .delete_checked(
                    &watch.storage_key,
                    &watch.owner,
                    &watch.repo,
                    watch.number,
                    revision,
                )
                .await;
            match deleted {
                Ok(()) => return Ok(()),
                Err(WriteError::Conflict) => {}
                Err(WriteError::Unavailable(error)) => {
                    return Err(unavailable("removing the watch", &error))
                }
            }
            let current = self
                .watches
                .get(&watch.storage_key, &watch.owner, &watch.repo, watch.number)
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
        let selection = match Selection::target(&args)? {
            None => Selection::All,
            Some(PrTarget::Pr(pr)) => Selection::One(pr),
            Some(branch) => {
                let github = self.github.as_ref().ok_or_else(no_credentials)?;
                let lookup = resolve(github, &branch, self.clock.now());
                Selection::One(ignoring_low_remaining_pauses(lookup).await?)
            }
        };
        let mut removed = Vec::new();
        for stored in self.own_watches(caller).await? {
            if !selection.matches(&stored) {
                continue;
            }
            self.remove(&stored).await?;
            removed.push(label(&stored));
        }
        if removed.is_empty() {
            if let Selection::One(pr) = selection {
                return Err(fail(format!(
                    "not_watching: this session isn't watching {}",
                    pr.label()
                )));
            }
        }
        Ok(json!({ "removed": removed }))
    }
}
