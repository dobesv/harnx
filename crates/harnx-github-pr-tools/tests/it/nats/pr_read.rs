// SPDX-License-Identifier: MIT OR Apache-2.0

//! The read tools against the mock: summaries, files, diffs, checks and comments, each
//! held to its output budget.

use super::{call, message, Env, Session, PR_URL};
use crate::{
    fetch::world_with,
    mock::{param, query_value, reply, Hit, Mock, Pr, SHA},
};
use axum::http::StatusCode;
use harnx_github_pr_tools::tools::GithubPrTools;
use harnx_toolset::{ToolInvocation, ToolInvocationContext, ToolInvokeError, Toolset};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

const GET: &str = "get_pull_request";
const FILES: &str = "list_pull_request_files";
const DIFF: &str = "get_pull_request_diff";
const CHECKS: &str = "get_pull_request_checks";
const COMMENTS: &str = "list_pull_request_comments";

/// Bytes of `value` as compact JSON, as the budget counts them.
pub fn encoded_len(value: &Value) -> usize {
    serde_json::to_vec(value).unwrap().len()
}

/// A pull request with the fields `get_pull_request` reports.
pub fn rich_pr(body: &str) -> Pr {
    let mut pr = Pr::open("o", "r");
    let pull = pr.pull.as_object_mut().unwrap();
    for (key, value) in [
        ("title", json!("Add the \"read\" tools")),
        ("body", json!(body)),
        ("draft", json!(false)),
        ("user", json!({"login": "alice"})),
        ("mergeable_state", json!("clean")),
        ("labels", json!([{"name": "enhancement"}])),
        ("created_at", json!("2026-01-01T00:00:00Z")),
        (
            "head",
            json!({"ref": "feature", "sha": SHA, "repo": {"full_name": "o/r"}}),
        ),
        (
            "base",
            json!({"ref": "main", "sha": "base5678", "repo": {"id": 99, "name": "r", "owner": {"login": "o"}, "full_name": "o/r"}}),
        ),
    ] {
        pull.insert(key.into(), value);
    }
    pr
}

async fn env_with(pr: Pr) -> Env {
    Env::with_mock(Mock::start(world_with(pr)).await).await
}

async fn read(env: &Env, session: &Session, tool: &str, extra: Value) -> Value {
    let mut args = extra;
    if args.get("repo").is_none() {
        args["pr_url"] = json!(PR_URL);
    }
    env.call(session, tool, args).await.unwrap()
}

fn file(index: usize) -> Value {
    json!({
        "filename": format!("src/f{index}.rs"), "status": "modified",
        "additions": 1, "deletions": 1, "changes": 2,
        "patch": format!("@@ -1 +1 @@\n-old {index}\n+new {index}"),
    })
}

#[tokio::test]
async fn get_pull_request_reports_the_summary_within_the_budget() {
    // Multibyte and escaped text, far over the default budget.
    let body = "é漢\"\\\n\u{1}".repeat(40_000);
    let env = env_with(rich_pr(&body)).await;
    let session = env.session().await;
    let result = read(&env, &session, GET, json!({})).await;
    assert_eq!(result["title"], "Add the \"read\" tools");
    assert_eq!(result["state"], "open");
    assert_eq!(result["draft"], false);
    assert_eq!(result["author"], "alice");
    assert_eq!(
        result["head"],
        json!({"ref": "feature", "sha": SHA, "repo": "o/r"})
    );
    assert_eq!(result["base"]["ref"], "main");
    assert_eq!(result["base"]["sha"], "base5678");
    assert_eq!(result["mergeable"], true);
    assert_eq!(result["mergeable_state"], "clean");
    assert_eq!(result["url"], PR_URL);
    assert_eq!(result["body_truncated"], true);
    assert_eq!(result["complete"], false);
    assert!(encoded_len(&result) <= 131_072, "{}", encoded_len(&result));
    assert!(result["body"].as_str().unwrap().starts_with("é漢"));

    let small = read(&env, &session, GET, json!({"max_output_bytes": 4096})).await;
    assert!(encoded_len(&small) <= 4096, "{}", encoded_len(&small));
    assert_eq!(small["title"], result["title"]);

    let refused = env
        .call(
            &session,
            GET,
            json!({"pr_url": PR_URL, "max_output_bytes": 4095}),
        )
        .await;
    assert!(message(refused).starts_with("invalid_request:"));
}

#[tokio::test]
async fn an_unfittable_minimal_result_is_output_budget_too_small() {
    let mut pr = rich_pr("body");
    pr.pull["title"] = json!("t".repeat(5000));
    let env = env_with(pr).await;
    let session = env.session().await;
    let error = env
        .call(
            &session,
            GET,
            json!({"pr_url": PR_URL, "max_output_bytes": 4096}),
        )
        .await;
    assert!(message(error).starts_with("output_budget_too_small:"));
}

#[tokio::test]
async fn files_are_paged_and_a_page_cap_leaves_the_list_incomplete() {
    let mut pr = rich_pr("");
    (0..250).for_each(|i| pr.push("files", file(i)));
    let env = env_with(pr).await;
    let session = env.session().await;
    let result = read(&env, &session, FILES, json!({"repo": "o/r", "number": 7})).await;
    let files = result["files"].as_array().unwrap();
    assert_eq!(files.len(), 250);
    assert_eq!(result["complete"], true);
    assert_eq!(result["omitted_items"], 0);
    assert_eq!(files[0]["filename"], "src/f0.rs");
    assert!(files[0].get("patch").is_none());
    let pages: Vec<_> = env
        .mock
        .hits()
        .iter()
        .filter(|hit| hit.route() == "repos/o/r/pulls/7/files")
        .map(|hit| (param(hit, "per_page"), param(hit, "page")))
        .collect();
    assert_eq!(
        pages,
        [
            (Some(100), Some(1)),
            (Some(100), Some(2)),
            (Some(100), Some(3))
        ]
    );

    env.mock
        .world()
        .prs
        .get_mut("o/r")
        .unwrap()
        .lists
        .insert("files", (0..3001).map(file).collect());
    let capped = read(&env, &session, FILES, json!({"max_output_bytes": 524_288})).await;
    assert_eq!(capped["complete"], false);
    assert_eq!(capped["incomplete_reason"], "page_cap");
    assert_eq!(capped["total_files"], 3000);
    assert!(encoded_len(&capped) <= 524_288);
    let small = read(&env, &session, FILES, json!({"max_output_bytes": 4096})).await;
    assert!(encoded_len(&small) <= 4096);
    assert!(small["omitted_items"].as_u64().unwrap() > 2900, "{small}");
}

#[tokio::test]
async fn the_diff_comes_from_the_diff_endpoint_and_is_cut_to_the_budget() {
    let mut pr = rich_pr("");
    let diff = format!("diff --git a/a b/a\n{}", "+é line\n".repeat(50_000));
    pr.diff = Some(diff.clone());
    let env = env_with(pr).await;
    let session = env.session().await;
    let result = read(&env, &session, DIFF, json!({"max_output_bytes": 8192})).await;
    assert_eq!(result["source"], "diff_api");
    assert_eq!(result["truncated"], true);
    assert_eq!(result["complete"], false);
    assert_eq!(result["total_bytes"], diff.len());
    assert_eq!(result["files_included"], 1);
    assert!(encoded_len(&result) <= 8192);
    let text = result["diff"].as_str().unwrap();
    assert!(text.starts_with("diff --git a/a b/a\n") && text.contains("bytes omitted"));
    let accept: Vec<_> = env
        .mock
        .hits()
        .iter()
        .filter(|hit| hit.route() == "repos/o/r/pulls/7")
        .map(|hit| hit.headers["accept"].to_str().unwrap().to_owned())
        .collect();
    assert_eq!(accept, ["application/vnd.github.diff"]);
}

/// Files with patches, one without and a pure rename.
fn files_pr() -> Pr {
    let mut pr = rich_pr("");
    pr.push("files", file(0));
    pr.push("files", file(1));
    pr.push(
        "files",
        json!({"filename": "big.bin", "status": "modified", "changes": 10}),
    );
    pr.push(
        "files",
        json!({"filename": "new.rs", "previous_filename": "old.rs", "status": "renamed", "changes": 0}),
    );
    pr
}

#[tokio::test]
async fn a_refused_or_oversized_diff_is_assembled_from_the_files_api() {
    // `diff: None` is GitHub's 406.
    let env = env_with(files_pr()).await;
    let session = env.session().await;
    let result = read(&env, &session, DIFF, json!({})).await;
    assert_eq!(result["source"], "files_api");
    // Two patches and the pure rename.
    assert_eq!(result["files_included"], 3);
    assert_eq!(
        result["files_without_patch"],
        json!([{"filename": "big.bin", "status": "modified"}])
    );
    assert_eq!(result["complete"], false);
    assert_eq!(result["incomplete_reason"], "upstream_omitted");
    assert!(result["diff"]
        .as_str()
        .unwrap()
        .contains("--- a/src/f1.rs\n+++ b/src/f1.rs\n@@ -1 +1 @@\n-old 1\n+new 1\n"));

    let mut oversized = files_pr();
    oversized.diff = Some("x".repeat(8 * 1024 * 1024 + 1));
    let env = env_with(oversized).await;
    let session = env.session().await;
    let result = read(&env, &session, DIFF, json!({})).await;
    assert_eq!(result["source"], "files_api");
    assert_eq!(result["files_included"], 3);
}

#[tokio::test]
async fn paths_select_files_without_the_diff_endpoint() {
    let mut pr = files_pr();
    pr.diff = Some("diff --git a/unused b/unused\n".into());
    let env = env_with(pr).await;
    let session = env.session().await;
    let result = read(
        &env,
        &session,
        DIFF,
        json!({"paths": ["src/f1.rs", "old.rs", "missing.rs"]}),
    )
    .await;
    assert_eq!(result["source"], "files_api");
    let text = result["diff"].as_str().unwrap();
    assert!(
        text.contains("b/src/f1.rs") && !text.contains("src/f0.rs"),
        "{text}"
    );
    // old.rs was renamed to new.rs without changes.
    assert!(
        text.contains("rename from old.rs\nrename to new.rs\n"),
        "{text}"
    );
    assert_eq!(result["paths_not_found"], json!(["missing.rs"]));
    assert_eq!(result["complete"], true);
    assert!(!env
        .mock
        .hits()
        .iter()
        .any(|hit| hit.route() == "repos/o/r/pulls/7"));
}

#[tokio::test]
async fn bad_paths_and_refs_are_refused_before_any_request() {
    let env = env_with(files_pr()).await;
    let session = env.session().await;
    let cases = [
        (DIFF, json!({"paths": []})),
        (DIFF, json!({"paths": ["src/f1.rs", "  "]})),
        (CHECKS, json!({"ref": "main..feature"})),
        (CHECKS, json!({"ref": "-x"})),
        (CHECKS, json!({"ref": "has space"})),
        (CHECKS, json!({"ref": "branch.lock"})),
    ];
    for (tool, mut args) in cases {
        args["pr_url"] = json!(PR_URL);
        let error = message(env.call(&session, tool, args.clone()).await);
        assert!(error.starts_with("invalid_request:"), "{args}: {error}");
    }
    assert!(env.mock.hits().is_empty(), "nothing was requested");
}

fn check_run(index: usize, conclusion: Option<&str>) -> Value {
    json!({
        "id": index, "name": format!("job {index}"),
        "status": if conclusion.is_some() { "completed" } else { "in_progress" },
        "conclusion": conclusion,
        "details_url": format!("https://ci.example/{index}"),
        "app": {"slug": "github-actions"},
        "started_at": "2026-01-01T00:00:00Z",
        "output": {"title": "Result", "summary": "s".repeat(5000)},
    })
}

#[tokio::test]
async fn checks_merge_the_combined_status_and_paged_check_runs() {
    let mut pr = rich_pr("");
    pr.push(
        "statuses",
        json!({"context": "ci/legacy", "state": "success", "description": "ok", "target_url": "https://ci.example/s"}),
    );
    pr.push("statuses", json!({"context": "lint", "state": "failure"}));
    for index in 0..150 {
        let conclusion = match index {
            0 => Some("failure"),
            1 => None,
            _ => Some("success"),
        };
        pr.push("check-runs", check_run(index, conclusion));
    }
    let env = env_with(pr).await;
    let session = env.session().await;
    let result = read(&env, &session, CHECKS, json!({"max_output_bytes": 524_288})).await;
    assert_eq!(result["sha"], SHA);
    assert_eq!(result["combined_status"]["state"], "failure");
    let statuses = result["combined_status"]["statuses"].as_array().unwrap();
    assert_eq!(statuses.len(), 2);
    assert_eq!(statuses[0]["context"], "ci/legacy");
    let runs = result["check_runs"].as_array().unwrap();
    assert_eq!(runs.len(), 150);
    assert_eq!(runs[0]["conclusion"], "failure");
    assert_eq!(runs[0]["details_url"], "https://ci.example/0");
    assert_eq!(runs[0]["app"], "github-actions");
    assert_eq!(runs[0]["output_summary_truncated"], true);
    assert_eq!(
        result["counts"],
        json!({"failure": 1, "in_progress": 1, "success": 148})
    );
    // Everything fit, but the summaries were cut to their own cap.
    assert_eq!(result["complete"], false);
    assert_eq!(result["incomplete_reason"], "summary_cap");
    let runs_hits: Vec<_> = env
        .mock
        .hits()
        .into_iter()
        .filter(|hit| hit.route().ends_with("/check-runs"))
        .collect();
    assert_eq!(runs_hits.len(), 2);
    assert_eq!(
        query_value(&runs_hits[0], "filter").as_deref(),
        Some("latest")
    );

    let small = read(
        &env,
        &session,
        CHECKS,
        json!({"ref": "main", "max_output_bytes": 4096}),
    )
    .await;
    assert!(encoded_len(&small) <= 4096);
    assert_eq!(small["complete"], false);
    // Runs were dropped, which matters more than their summaries' cap.
    assert_eq!(small["incomplete_reason"], "output_budget");
    assert!(small["omitted_check_runs"].as_u64().unwrap() > 100);
}

#[tokio::test]
async fn a_page_cap_on_check_runs_outranks_the_summary_cap() {
    let mut pr = rich_pr("");
    (0..1001).for_each(|i| pr.push("check-runs", check_run(i, Some("success"))));
    let env = env_with(pr).await;
    let session = env.session().await;
    let result = read(&env, &session, CHECKS, json!({"max_output_bytes": 524_288})).await;
    assert_eq!(result["complete"], false);
    assert_eq!(result["incomplete_reason"], "page_cap");
}

#[tokio::test]
async fn a_ref_is_resolved_to_one_commit_for_both_lists() {
    let mut pr = rich_pr("");
    pr.push("statuses", json!({"context": "ci", "state": "success"}));
    let mut run = check_run(0, Some("success"));
    run["output"]["summary"] = "short".into();
    pr.push("check-runs", run);
    let env = env_with(pr).await;
    let session = env.session().await;
    let result = read(&env, &session, CHECKS, json!({"ref": "feature/x"})).await;
    // The branch's commit, not its name, and short summaries leave the result complete.
    assert_eq!(result["sha"], SHA);
    assert_eq!(result["complete"], true, "{result}");
    let routes: Vec<String> = env
        .mock
        .hits()
        .iter()
        .map(|hit| hit.route().to_owned())
        .collect();
    assert_eq!(
        routes,
        [
            "repos/o/r/commits/feature%2Fx".to_owned(),
            format!("repos/o/r/commits/{SHA}/status"),
            format!("repos/o/r/commits/{SHA}/check-runs"),
        ]
    );

    // A full commit SHA, SHA-1 or SHA-256 in either case, needs no lookup.
    for (given, sha) in [
        ("a".repeat(40), "a".repeat(40)),
        ("ABCDEF".repeat(6) + "ABCD", "abcdef".repeat(6) + "abcd"),
        ("b".repeat(64), "b".repeat(64)),
    ] {
        env.mock.clear();
        let result = read(&env, &session, CHECKS, json!({"ref": given})).await;
        assert_eq!(result["sha"], sha.as_str());
        assert!(env.mock.hits().iter().all(|hit| hit
            .route()
            .starts_with(&format!("repos/o/r/commits/{sha}/"))));
    }
}

/// GitHub's answer to a ref lookup is used lowercased, as a SHA passed in is.
#[tokio::test]
async fn an_uppercase_sha_from_a_ref_lookup_is_lowercased() {
    let mut pr = rich_pr("");
    pr.pull["head"]["sha"] = SHA.to_uppercase().into();
    let env = env_with(pr).await;
    let session = env.session().await;
    let result = read(&env, &session, CHECKS, json!({"ref": "main"})).await;
    assert_eq!(result["sha"], SHA);
    let routes: Vec<String> = env
        .mock
        .hits()
        .iter()
        .map(|hit| hit.route().to_owned())
        .collect();
    assert_eq!(
        routes,
        [
            "repos/o/r/commits/main".to_owned(),
            format!("repos/o/r/commits/{SHA}/status"),
            format!("repos/o/r/commits/{SHA}/check-runs"),
        ]
    );
}

/// Marking capped summaries after fitting keeps the result in budget, including at the
/// smallest budget where nothing is dropped and `summary_cap` is the reason.
#[tokio::test]
async fn a_summary_capped_result_fits_its_budget_to_the_byte() {
    let mut pr = rich_pr("");
    pr.push("statuses", json!({"context": "ci", "state": "success"}));
    (0..2).for_each(|i| pr.push("check-runs", check_run(i, Some("failure"))));
    let env = env_with(pr).await;
    let session = env.session().await;
    let roomy = read(&env, &session, CHECKS, json!({"max_output_bytes": 524_288})).await;
    assert_eq!(roomy["incomplete_reason"], "summary_cap");
    let size = encoded_len(&roomy);
    let mut first_capped = None;
    for budget in size - 40..=size + 60 {
        let result = read(&env, &session, CHECKS, json!({"max_output_bytes": budget})).await;
        assert!(
            encoded_len(&result) <= budget,
            "{budget}: {}",
            encoded_len(&result)
        );
        let reason = result["incomplete_reason"].as_str().unwrap();
        match (reason, first_capped) {
            ("summary_cap", None) => first_capped = Some(budget),
            ("summary_cap", Some(_)) | ("output_budget", None) => {}
            _ => panic!("{budget}: {reason} after summary_cap at {first_capped:?}"),
        }
    }
    assert!(
        first_capped.is_some(),
        "never summary_cap up to {}",
        size + 60
    );
}

#[tokio::test]
async fn a_ref_lookup_that_fails_or_isnt_a_sha_reads_nothing() {
    const LOOKUP: &str = "repos/o/r/commits/main";
    let cases: [(StatusCode, &str, &str); 5] = [
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            "github_request_failed:",
        ),
        (StatusCode::BAD_GATEWAY, "", "github_unavailable:"),
        (StatusCode::OK, "abc1234", "github_unavailable:"),
        (
            StatusCode::OK,
            "<html>not a sha</html>",
            "github_unavailable:",
        ),
        (StatusCode::OK, &"g".repeat(40), "github_unavailable:"),
    ];
    for (status, body, code) in cases {
        let body = body.to_owned();
        let env = Env::with_hook(world_with(rich_pr("")), move |hit: &Hit| {
            (hit.route() == LOOKUP).then(|| reply(status, &[], body.clone()))
        })
        .await;
        let session = env.session().await;
        let args = json!({"pr_url": PR_URL, "ref": "main"});
        let error = message(env.call(&session, CHECKS, args).await);
        assert!(error.starts_with(code), "{status}: {error}");
        let routes: Vec<String> = env
            .mock
            .hits()
            .iter()
            .map(|hit| hit.route().to_owned())
            .collect();
        assert!(routes.iter().all(|route| route == LOOKUP), "{routes:?}");
    }
}

#[tokio::test]
async fn checks_fit_the_smallest_budget_with_few_or_no_statuses() {
    for statuses in [vec![], vec![json!({"context": "ci", "state": "success"})]] {
        let mut pr = rich_pr("");
        statuses.iter().for_each(|s| pr.push("statuses", s.clone()));
        // Long summaries fill the budget right up to the reserve for statuses.
        (0..40).for_each(|i| pr.push("check-runs", check_run(i, Some("failure"))));
        let env = env_with(pr).await;
        let session = env.session().await;
        for budget in 4096..4160 {
            let result = read(&env, &session, CHECKS, json!({"max_output_bytes": budget})).await;
            assert!(
                encoded_len(&result) <= budget,
                "{budget}: {}",
                encoded_len(&result)
            );
            assert_eq!(
                result["combined_status"]["statuses"]
                    .as_array()
                    .unwrap()
                    .len(),
                statuses.len()
            );
            assert_eq!(result["omitted_statuses"], 0);
            assert_eq!(result["complete"], false);
        }
    }
}

/// The `body` of each listed comment, in order.
fn bodies(result: &Value) -> Vec<Value> {
    result["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["body"].clone())
        .collect()
}

fn authored(id: u64, at: &str, body: &str) -> Value {
    json!({
        "id": id, "user": {"login": "bob"}, "body": body, "created_at": at,
        "html_url": format!("https://github.com/o/r/pull/7#c{id}"),
    })
}

#[tokio::test]
async fn comments_merge_three_sources_in_time_order_and_honor_since() {
    let mut pr = rich_pr("");
    pr.push(
        "issue-comments",
        authored(1, "2026-01-01T00:00:03Z", "third"),
    );
    pr.push(
        "issue-comments",
        authored(2, "2026-01-01T00:00:01Z", "first"),
    );
    let mut review = authored(3, "", "looks good");
    review["submitted_at"] = json!("2026-01-01T00:00:02Z");
    review["state"] = json!("APPROVED");
    pr.push("reviews", review);
    // A pending review has no submitted time and isn't listed.
    pr.push("reviews", authored(4, "", "draft"));
    let mut inline = authored(5, "2026-01-01T00:00:04Z", "nit");
    inline["path"] = json!("src/lib.rs");
    inline["line"] = json!(12);
    inline["in_reply_to_id"] = json!(9);
    pr.push("review-comments", inline);
    let env = env_with(pr).await;
    let session = env.session().await;
    let result = read(&env, &session, COMMENTS, json!({})).await;
    let items = result["items"].as_array().unwrap();
    let kinds: Vec<_> = items
        .iter()
        .map(|i| (i["kind"].clone(), i["body"].clone()))
        .collect();
    assert_eq!(
        kinds,
        [
            (json!("comment"), json!("first")),
            (json!("review"), json!("looks good")),
            (json!("comment"), json!("third")),
            (json!("review_comment"), json!("nit")),
        ]
    );
    assert_eq!(items[1]["state"], "APPROVED");
    assert_eq!(items[3]["path"], "src/lib.rs");
    assert_eq!(items[3]["line"], 12);
    assert_eq!(items[3]["in_reply_to_id"], 9);
    assert_eq!(items[0]["author"], "bob");
    assert_eq!(result["complete"], true);
    assert!(result.get("next_since").is_none(), "{result}");

    let since = read(
        &env,
        &session,
        COMMENTS,
        json!({"since": "2026-01-01T00:00:02Z"}),
    )
    .await;
    let bodies: Vec<_> = since["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["body"].clone())
        .collect();
    assert_eq!(bodies, [json!("looks good"), json!("third"), json!("nit")]);
    let sent = env
        .mock
        .hits()
        .into_iter()
        .rev()
        .find(|hit| hit.route() == "repos/o/r/issues/7/comments")
        .unwrap();
    assert_eq!(
        query_value(&sent, "since").as_deref(),
        Some("2026-01-01T00:00:02Z")
    );
    let bad = env
        .call(
            &session,
            COMMENTS,
            json!({"pr_url": PR_URL, "since": "yesterday"}),
        )
        .await;
    assert!(message(bad).starts_with("invalid_request:"));
}

#[tokio::test]
async fn a_cut_comment_list_says_where_to_continue() {
    let mut pr = rich_pr("");
    for id in 0..40 {
        let at = format!("2026-01-01T00:{:02}:00Z", id);
        pr.push("issue-comments", authored(id, &at, &"long ".repeat(200)));
    }
    let env = env_with(pr).await;
    let session = env.session().await;
    let result = read(&env, &session, COMMENTS, json!({"max_output_bytes": 4096})).await;
    assert!(encoded_len(&result) <= 4096);
    assert_eq!(result["complete"], false);
    let included = result["items"].as_array().unwrap().len();
    assert_eq!(result["omitted_items"], 40 - included);
    assert_eq!(
        result["next_since"],
        format!("2026-01-01T00:{included:02}:00Z")
    );
}

#[tokio::test]
async fn read_tools_need_an_attested_session() {
    let env = Env::start().await;
    for tool in [GET, FILES, DIFF, CHECKS, COMMENTS] {
        let error = env
            .tools
            .invoke_with_context(ToolInvocation {
                tool: tool.into(),
                args: json!({"pr_url": PR_URL}),
                context: ToolInvocationContext::default(),
                cancel: CancellationToken::new(),
            })
            .await;
        assert!(message(error).starts_with("session_unattested:"), "{tool}");
        let error = GithubPrTools::new(None)
            .invoke(tool, json!({"pr_url": PR_URL}), CancellationToken::new())
            .await;
        assert!(
            matches!(&error, Err(ToolInvokeError::Recoverable(m)) if m.starts_with("session_unattested:")),
            "{tool}: {error:?}"
        );
    }
    let session = env.session().await;
    let no_credentials = env.tools_with(None, None);
    let error = call(&no_credentials, &session, GET, json!({"pr_url": PR_URL})).await;
    assert!(message(error).starts_with("github_credentials_missing:"));
}

#[tokio::test]
async fn a_capped_comment_source_leaves_the_list_incomplete() {
    let mut pr = rich_pr("");
    let mut review = authored(1, "", "early review");
    review["submitted_at"] = json!("2025-12-31T00:00:00Z");
    review["state"] = json!("COMMENTED");
    pr.push("reviews", review);
    // 1001 conversation comments, all newer than the review: page 10 is full, so the
    // 11th page (the newest comment) is never read. The list holds the review and the
    // first 1000 comments, nothing cut for the budget, yet it isn't complete.
    let start = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z").unwrap();
    for id in 0..1001 {
        let at = (start + chrono::Duration::seconds(id))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        pr.push("issue-comments", authored(100 + id as u64, &at, "c"));
    }
    // Read in full, but after the capped source's last read item: unread comments may
    // come before it, so it's left out and the continuation must not jump past them.
    let mut late = authored(5000, "2026-02-01T00:00:00Z", "late nit");
    late["path"] = json!("src/lib.rs");
    pr.push("review-comments", late);
    let env = env_with(pr).await;
    let session = env.session().await;
    let result = read(
        &env,
        &session,
        COMMENTS,
        json!({"max_output_bytes": 524_288}),
    )
    .await;
    let items = result["items"].as_array().unwrap();
    assert_eq!(items.len(), 1001);
    assert_eq!(items[0]["kind"], "review");
    assert_eq!(result["omitted_items"], 1);
    assert!(result.get("same_second_skipped").is_none(), "{result}");
    assert_eq!(result["complete"], false);
    assert_eq!(result["incomplete_reason"], "page_cap");
    assert_eq!(result["next_since"], "2026-01-01T00:16:39Z");
    assert!(!env
        .mock
        .hits()
        .iter()
        .any(|hit| hit.route() == "repos/o/r/issues/7/comments" && param(hit, "page") == Some(11)));
}

#[tokio::test]
async fn comments_sharing_a_second_never_repeat_the_same_page() {
    let mut pr = rich_pr("");
    for id in 0..40 {
        pr.push(
            "issue-comments",
            authored(id, "2026-01-01T00:00:00Z", &"long ".repeat(200)),
        );
    }
    pr.push(
        "issue-comments",
        authored(99, "2026-01-01T00:00:05Z", "later"),
    );
    let env = env_with(pr).await;
    let session = env.session().await;
    let budget = json!({"max_output_bytes": 4096});
    let first = read(&env, &session, COMMENTS, budget.clone()).await;
    assert!(encoded_len(&first) <= 4096);
    let included = first["items"].as_array().unwrap().len();
    assert!(included > 0 && included < 40, "{included}");
    // Calling again from 00:00:00 would return the same page: move to the next second.
    assert_eq!(first["next_since"], "2026-01-01T00:00:01Z");
    assert_eq!(first["same_second_skipped"], 40 - included);
    let mut next = budget;
    next["since"] = first["next_since"].clone();
    let second = read(&env, &session, COMMENTS, next).await;
    let bodies = bodies(&second);
    assert_eq!(bodies, [json!("later")]);
    assert!(second.get("next_since").is_none(), "{second}");
}

#[tokio::test]
async fn a_capped_review_list_doesnt_cut_the_other_sources() {
    let mut pr = rich_pr("");
    let start = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z").unwrap();
    for id in 0..1001 {
        let mut review = authored(id, "", "r");
        review["submitted_at"] = json!((start + chrono::Duration::seconds(id as i64))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
        review["state"] = json!("COMMENTED");
        pr.push("reviews", review);
    }
    pr.push(
        "issue-comments",
        authored(5000, "2026-02-01T00:00:00Z", "after"),
    );
    let env = env_with(pr).await;
    let session = env.session().await;
    let result = read(
        &env,
        &session,
        COMMENTS,
        json!({"max_output_bytes": 524_288}),
    )
    .await;
    let items = result["items"].as_array().unwrap();
    // Reviews take no `since`, so no continuation could reach the 1001st: the list isn't
    // cut at the 1000th review and has no next_since that would refetch the same pages.
    assert_eq!(items.len(), 1001);
    assert_eq!(items[1000]["body"], "after");
    assert_eq!(result["complete"], false);
    assert_eq!(result["incomplete_reason"], "page_cap");
    assert!(result.get("next_since").is_none(), "{result}");
}

#[tokio::test]
async fn edited_old_comments_filling_the_page_cap_dont_move_the_cursor() {
    // GitHub filters comments by update time: 1000 old comments edited after `since`
    // fill the capped read, and the new comment behind them is out of reach.
    let mut pr = rich_pr("");
    for id in 0..1000 {
        pr.push(
            "issue-comments",
            authored(id, "2025-06-01T00:00:00Z", "old, edited later"),
        );
    }
    pr.push(
        "issue-comments",
        authored(1000, "2026-01-01T00:00:01Z", "new, unread"),
    );
    let mut inline = authored(2000, "2026-01-01T00:00:02Z", "inline");
    inline["path"] = json!("src/lib.rs");
    pr.push("review-comments", inline);
    let env = env_with(pr).await;
    let session = env.session().await;
    let result = read(
        &env,
        &session,
        COMMENTS,
        json!({"since": "2026-01-01T00:00:00Z", "max_output_bytes": 524_288}),
    )
    .await;
    let bodies = bodies(&result);
    assert_eq!(bodies, [json!("inline")]);
    assert_eq!(result["complete"], false);
    assert_eq!(result["incomplete_reason"], "page_cap");
    // No next_since: one past 00:00:01 would skip the unread comment for good.
    assert!(result.get("next_since").is_none(), "{result}");
}

/// A stalled source with another source cut to fit: the first inline comment left out
/// would make a `next_since` past the stalled source's unread comment.
#[tokio::test]
async fn a_stalled_source_keeps_a_budget_cut_from_moving_the_cursor() {
    let mut pr = rich_pr("");
    for id in 0..1000 {
        pr.push(
            "issue-comments",
            authored(id, "2025-06-01T00:00:00Z", "old, edited later"),
        );
    }
    pr.push(
        "issue-comments",
        authored(1000, "2026-01-01T00:00:01Z", "new, unread"),
    );
    for index in 0..40 {
        let at = format!("2026-01-01T00:{:02}:02Z", index + 1);
        let mut inline = authored(2000 + index, &at, &"i".repeat(500));
        inline["path"] = json!("src/lib.rs");
        pr.push("review-comments", inline);
    }
    let env = env_with(pr).await;
    let session = env.session().await;
    let result = read(
        &env,
        &session,
        COMMENTS,
        json!({"since": "2026-01-01T00:00:00Z", "max_output_bytes": 4096}),
    )
    .await;
    assert!(result["omitted_items"].as_u64().unwrap() > 0, "{result}");
    assert!(encoded_len(&result) <= 4096);
    assert_eq!(result["complete"], false);
    assert_eq!(result["incomplete_reason"], "page_cap");
    // Any next_since would be at 00:01:02 or later, past the comment at 00:00:01.
    assert!(result.get("next_since").is_none(), "{result}");
}
