// SPDX-License-Identifier: MIT OR Apache-2.0

//! The read-only pull request tools. Each resolves its target, reads GitHub with one
//! credential and fits its result to the caller's output budget (`output`).

mod checks;
mod comments;
mod continuation;
mod diff;

use super::{
    output::{self, Cut, ListField, TextField},
    register::{no_credentials, pr_error, resolve},
    rest::{with_api, Api, ApiError},
    specs::{ReadArgs, Targeted},
    GithubAccess, ToolDeps, ToolResult,
};
use crate::{
    pr_ref::{PrRef, PrTarget},
    watch::ignoring_low_remaining_pauses,
};
use harnx_toolset::ToolInvokeError;
use serde_json::{json, Value};

/// Pages read per list: 3000 files (GitHub's limit) at 100 per page.
const FILE_PAGES: u32 = 30;

/// A resolved read: the GitHub access, the pull request and the output budget.
pub(super) struct Target<'a> {
    pub access: &'a GithubAccess,
    pub pr: PrRef,
    pub budget: usize,
}

impl ToolDeps {
    /// Check the budget, then resolve the pull request `args` names.
    pub(super) async fn target(
        &self,
        args: &impl Targeted,
        max_output_bytes: Option<u64>,
    ) -> Result<Target<'_>, ToolInvokeError> {
        let budget = output::budget(max_output_bytes)?;
        let access = self.github.as_ref().ok_or_else(no_credentials)?;
        let target = PrTarget::from_args(args.target()).map_err(pr_error)?;
        let pr = ignoring_low_remaining_pauses(resolve(access, &target, self.clock.now())).await?;
        Ok(Target { access, pr, budget })
    }

    /// Run `read` with a credential for the target's repository.
    pub(super) async fn read<T, F, Fut>(
        &self,
        target: &Target<'_>,
        read: F,
    ) -> Result<T, ToolInvokeError>
    where
        F: Fn(Api) -> Fut,
        Fut: std::future::Future<Output = Result<T, ApiError>>,
    {
        with_api(target.access, &target.pr, self.clock.now(), read).await
    }

    pub(super) async fn get_pull_request(&self, args: ReadArgs) -> ToolResult {
        let target = self.target(&args, args.max_output_bytes).await?;
        let pr = &target.pr;
        let pull = self
            .read(&target, |api| async move { pull(&api, pr).await })
            .await?;
        let mut result = summary(pr, &pull);
        let field = TextField {
            key: "body",
            flag: "body_truncated",
            how: Cut::HeadTail,
        };
        output::fit_text(&mut result, field, target.budget)?;
        Ok(result)
    }

    pub(super) async fn list_files(&self, args: ReadArgs) -> ToolResult {
        let target = self.target(&args, args.max_output_bytes).await?;
        let pr = &target.pr;
        let files = self
            .read(&target, |api| async move { files(&api, pr).await })
            .await?;
        let mut result = json!({
            "pull_request": pr.label(),
            "total_files": files.items.len(),
            "complete": true,
        });
        if files.capped {
            result["complete"] = false.into();
            result["incomplete_reason"] = "page_cap".into();
        }
        let items = files.items.iter().map(file_entry).collect();
        let field = ListField {
            path: &["files"],
            omitted: "omitted_items",
            text: None,
            already_omitted: 0,
        };
        output::fit_list(&mut result, field, items, target.budget)?;
        Ok(result)
    }
}

/// The pull request itself.
pub(super) async fn pull(api: &Api, pr: &PrRef) -> Result<Value, ApiError> {
    let number = pr.number.to_string();
    api.json(api.url(pr, &["pulls", &number])).await
}

/// Every changed file, up to GitHub's 3000.
pub(super) async fn files(api: &Api, pr: &PrRef) -> Result<super::rest::Paged, ApiError> {
    let number = pr.number.to_string();
    let url = api.url(pr, &["pulls", &number, "files"]);
    api.paged(&url, None, FILE_PAGES).await
}

fn file_entry(file: &Value) -> Value {
    json!({
        "filename": file["filename"],
        "status": file["status"],
        "additions": file["additions"],
        "deletions": file["deletions"],
        "changes": file["changes"],
        "previous_filename": file["previous_filename"],
    })
}

fn branch(side: &Value) -> Value {
    json!({
        "ref": side["ref"],
        "sha": side["sha"],
        "repo": side["repo"]["full_name"],
    })
}

/// `get_pull_request`'s result before fitting.
fn summary(pr: &PrRef, pull: &Value) -> Value {
    let labels: Vec<&Value> = pull["labels"]
        .as_array()
        .map(|labels| labels.iter().map(|label| &label["name"]).collect())
        .unwrap_or_default();
    json!({
        "pull_request": pr.label(),
        "url": pull["html_url"],
        "number": pull["number"],
        "title": pull["title"],
        "state": pull["state"],
        "draft": pull["draft"],
        "merged": pull["merged"],
        "author": pull["user"]["login"],
        "base": branch(&pull["base"]),
        "head": branch(&pull["head"]),
        "mergeable": pull["mergeable"],
        "mergeable_state": pull["mergeable_state"],
        "labels": labels,
        "commits": pull["commits"],
        "additions": pull["additions"],
        "deletions": pull["deletions"],
        "changed_files": pull["changed_files"],
        "created_at": pull["created_at"],
        "updated_at": pull["updated_at"],
        "closed_at": pull["closed_at"],
        "merged_at": pull["merged_at"],
        "body": pull["body"].as_str().unwrap_or_default(),
        "complete": true,
    })
}
