// SPDX-License-Identifier: MIT OR Apache-2.0

//! `get_pull_request_checks`: the combined commit status and the check runs of the head
//! commit (or a given ref), with counts by conclusion.

use super::{pull, ToolDeps};
use crate::{
    pr_ref::PrRef,
    tools::{
        fail,
        output::{self, Cut, ListField},
        rest::{Api, ApiError, Paged},
        specs::ChecksArgs,
        ToolResult,
    },
};
use harnx_toolset::ToolInvokeError;
use serde_json::{json, Map, Value};

/// Pages of statuses and of check runs read (1000 each at 100 per page).
const CHECK_PAGES: u32 = 10;
/// Statuses get at most 1/this of the budget.
const STATUSES_SHARE: usize = 4;
/// Bytes of a check run's output summary kept before the budget applies.
const SUMMARY_BYTES: usize = 2048;

struct Checks {
    sha: String,
    combined: Paged,
    runs: Paged,
}

impl ToolDeps {
    pub(in crate::tools) async fn get_checks(&self, args: ChecksArgs) -> ToolResult {
        let git_ref = args.git_ref.as_deref();
        if let Some(git_ref) = git_ref {
            check_ref(git_ref)?;
        }
        let target = self.target(&args, args.max_output_bytes).await?;
        let pr = &target.pr;
        let checks = self.read(&target, |api| read(api, pr, git_ref)).await?;
        let runs: Vec<Value> = checks.runs.items.iter().map(check_run).collect();
        let statuses: Vec<Value> = checks.combined.items.iter().map(status).collect();
        let mut result = json!({
            "pull_request": pr.label(),
            "sha": checks.sha,
            "combined_status": {
                "state": checks.combined.first["state"],
                "total_count": checks.combined.first["total_count"],
            },
            "check_runs_total": checks.runs.first["total_count"],
            "counts": counts(&runs),
            "complete": true,
        });
        if checks.combined.capped || checks.runs.capped {
            result["complete"] = false.into();
            result["incomplete_reason"] = "page_cap".into();
        }
        let summary_capped = runs
            .iter()
            .any(|run| run.get("output_summary_truncated").is_some());
        // Statuses are few and short; check runs carry the failure details, so they get
        // the budget less at most a quarter.
        output::fit_two_lists(
            &mut result,
            (RUNS_FIELD, runs),
            (STATUSES_FIELD, statuses, STATUSES_SHARE),
            target.budget,
        )?;
        // Each summary is cut to SUMMARY_BYTES whatever the budget, the full text behind
        // the run's details_url. That's the reason only when nothing was dropped: a page
        // cap or budget cut tells the caller more.
        if summary_capped && result["complete"] == true {
            result["complete"] = false.into();
            result["incomplete_reason"] = "summary_cap".into();
        }
        Ok(result)
    }
}

const RUNS_FIELD: ListField<'static> = ListField {
    path: &["check_runs"],
    omitted: "omitted_check_runs",
    text: Some("output_summary"),
    already_omitted: 0,
};

const STATUSES_FIELD: ListField<'static> = ListField {
    path: &["combined_status", "statuses"],
    omitted: "omitted_statuses",
    text: None,
    already_omitted: 0,
};

/// Longest `ref` accepted; GitHub's branch and tag names stop well short of it.
const MAX_REF_LEN: usize = 255;

/// A `ref` Git could name: a commit SHA, branch or tag. Checked before any request, so a
/// typo isn't sent (GitHub's answer to a ref that doesn't exist varies).
fn check_ref(git_ref: &str) -> Result<(), ToolInvokeError> {
    if bad_ref_shape(git_ref) || git_ref.chars().any(bad_ref_char) {
        return Err(fail(format!(
            "invalid_request: ref {git_ref:?} isn't a commit SHA, branch or tag name"
        )));
    }
    Ok(())
}

/// Git's refname rules on the whole name (git-check-ref-format).
fn bad_ref_shape(git_ref: &str) -> bool {
    git_ref.is_empty()
        || git_ref.len() > MAX_REF_LEN
        || git_ref.starts_with(['-', '/', '.'])
        || git_ref.ends_with(['/', '.'])
        || git_ref.ends_with(".lock")
        || ["..", "//", "@{"].iter().any(|bad| git_ref.contains(bad))
}

fn bad_ref_char(c: char) -> bool {
    c.is_whitespace() || c.is_control() || matches!(c, '~' | '^' | ':' | '?' | '*' | '[' | '\\')
}

/// Media type for which GitHub answers a commit request with only its SHA.
const SHA_MEDIA_TYPE: &str = "application/vnd.github.sha";
/// Hex digits in a SHA-256 commit ID, the longest Git has.
const MAX_SHA_HEX: usize = 64;
/// More than a SHA-256 commit ID and a newline.
const SHA_BODY_CAP_BYTES: usize = 1024;

fn is_commit_sha(text: &str) -> bool {
    matches!(text.len(), 40 | MAX_SHA_HEX) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The commit `git_ref` names now. Both lists are then read for that one commit, so a
/// branch that moves between the two requests can't mix two commits' results.
async fn resolve(api: &Api, pr: &PrRef, git_ref: &str) -> Result<String, ApiError> {
    if is_commit_sha(git_ref) {
        return Ok(git_ref.to_ascii_lowercase());
    }
    let url = api.url(pr, &["commits", git_ref]);
    let response = api
        .get(url, Some(SHA_MEDIA_TYPE), SHA_BODY_CAP_BYTES)
        .await?;
    if !response.status.is_success() {
        return Err(ApiError::Status {
            status: response.status,
            url: response.url,
        });
    }
    let sha = String::from_utf8_lossy(&response.body).trim().to_owned();
    if !is_commit_sha(&sha) {
        return Err(ApiError::Malformed(format!(
            "{}: not a commit SHA",
            response.url
        )));
    }
    Ok(sha.to_ascii_lowercase())
}

async fn read(api: Api, pr: &PrRef, git_ref: Option<&str>) -> Result<Checks, ApiError> {
    let sha = match git_ref {
        Some(git_ref) => resolve(&api, pr, git_ref).await?,
        None => pull(&api, pr).await?["head"]["sha"]
            .as_str()
            .ok_or_else(|| ApiError::Malformed("pull request without a head SHA".into()))?
            .to_owned(),
    };
    let combined = api.url(pr, &["commits", &sha, "status"]);
    let combined = api.paged(&combined, Some("statuses"), CHECK_PAGES).await?;
    let mut runs = api.url(pr, &["commits", &sha, "check-runs"]);
    runs.query_pairs_mut().append_pair("filter", "latest");
    let runs = api.paged(&runs, Some("check_runs"), CHECK_PAGES).await?;
    Ok(Checks {
        sha,
        combined,
        runs,
    })
}

fn status(status: &Value) -> Value {
    json!({
        "context": status["context"],
        "state": status["state"],
        "description": status["description"],
        "target_url": status["target_url"],
    })
}

fn check_run(run: &Value) -> Value {
    let summary = run["output"]["summary"].as_str().unwrap_or_default();
    let (summary, cut) = output::cut(summary, SUMMARY_BYTES, Cut::HeadTail);
    let mut entry = json!({
        "name": run["name"],
        "status": run["status"],
        "conclusion": run["conclusion"],
        "details_url": run["details_url"],
        "app": run["app"]["slug"],
        "started_at": run["started_at"],
        "completed_at": run["completed_at"],
        "output_title": run["output"]["title"],
        "output_summary": summary,
    });
    if cut {
        entry["output_summary_truncated"] = true.into();
    }
    entry
}

/// Check runs by conclusion; a run still going counts under its status.
fn counts(runs: &[Value]) -> Value {
    let mut counts = Map::new();
    for run in runs {
        let key = run["conclusion"]
            .as_str()
            .or_else(|| run["status"].as_str())
            .unwrap_or("unknown");
        let count = counts.entry(key).or_insert(Value::from(0));
        *count = Value::from(count.as_u64().unwrap_or(0) + 1);
    }
    Value::Object(counts)
}
