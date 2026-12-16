// SPDX-License-Identifier: MIT OR Apache-2.0

//! `get_pull_request_diff`: GitHub's unified diff, or the diff assembled from per-file
//! patches when paths are given, the diff endpoint refuses (406) or the diff is over the
//! body cap.

use super::{files, ToolDeps};
use crate::{
    pr_ref::PrRef,
    tools::{
        fail,
        output::{self, Cut, TextField},
        rest::{Api, ApiError},
        specs::{DiffArgs, MAX_DIFF_PATHS},
        ToolResult,
    },
};
use harnx_github::Error as GithubError;
use harnx_toolset::ToolInvokeError;
use reqwest::StatusCode;
use serde_json::{json, Value};

const DIFF_MEDIA_TYPE: &str = "application/vnd.github.diff";
/// Largest diff read from the diff endpoint; bigger ones come from the files API.
const DIFF_BODY_CAP_BYTES: usize = 8 * 1024 * 1024;

/// The diff before fitting.
#[derive(Debug, Default)]
struct Diff {
    text: String,
    from_files: bool,
    files_without_patch: Vec<Value>,
    paths_not_found: Vec<String>,
    capped: bool,
}

impl ToolDeps {
    pub(in crate::tools) async fn get_diff(&self, args: DiffArgs) -> ToolResult {
        let paths = checked_paths(args.paths.as_deref())?;
        let target = self.target(&args, args.max_output_bytes).await?;
        let diff = self
            .read(&target, |api| read(api, &target.pr, paths))
            .await?;
        let pr = &target.pr;
        let mut result = json!({
            "pull_request": pr.label(),
            "source": if diff.from_files { "files_api" } else { "diff_api" },
            "total_bytes": diff.text.len(),
            "files_included": diff.text.lines().filter(|l| l.starts_with("diff --git ")).count(),
            "truncated": false,
            "complete": true,
        });
        if !diff.files_without_patch.is_empty() {
            result["files_without_patch"] = diff.files_without_patch.into();
            result["complete"] = false.into();
            result["incomplete_reason"] = "upstream_omitted".into();
        }
        if diff.capped {
            result["complete"] = false.into();
            result["incomplete_reason"] = "page_cap".into();
        }
        if !paths.is_empty() {
            result["paths_not_found"] = diff.paths_not_found.into();
        }
        result["diff"] = diff.text.into();
        let field = TextField {
            key: "diff",
            flag: "truncated",
            how: Cut::HeadTail,
        };
        output::fit_text(&mut result, field, target.budget)?;
        Ok(result)
    }
}

/// `paths` as given: absent means the whole diff, so an explicit list must name 1 to
/// `MAX_DIFF_PATHS` non-blank paths (an empty one would silently read everything).
fn checked_paths(paths: Option<&[String]>) -> Result<&[String], ToolInvokeError> {
    let Some(paths) = paths else {
        return Ok(&[]);
    };
    if paths.is_empty() || paths.len() > MAX_DIFF_PATHS {
        return Err(fail(format!(
            "invalid_request: paths must list 1 to {MAX_DIFF_PATHS} files; omit it for the whole diff"
        )));
    }
    if paths.iter().any(|path| path.trim().is_empty()) {
        return Err(fail("invalid_request: paths can't contain a blank path"));
    }
    Ok(paths)
}

async fn read(api: Api, pr: &PrRef, paths: &[String]) -> Result<Diff, ApiError> {
    if paths.is_empty() {
        let number = pr.number.to_string();
        let url = api.url(pr, &["pulls", &number]);
        match api
            .get(url, Some(DIFF_MEDIA_TYPE), DIFF_BODY_CAP_BYTES)
            .await
        {
            Ok(response) if response.status.is_success() => {
                return Ok(Diff {
                    text: String::from_utf8_lossy(&response.body).into_owned(),
                    ..Diff::default()
                });
            }
            // GitHub refuses diffs over its own limits with 406; read per-file patches.
            Ok(response) if response.status == StatusCode::NOT_ACCEPTABLE => {}
            Ok(response) => {
                return Err(ApiError::Status {
                    status: response.status,
                    url: response.url,
                })
            }
            Err(ApiError::Github(GithubError::BodyTooLarge { .. })) => {}
            Err(error) => return Err(error),
        }
    }
    let listed = files(&api, pr).await?;
    Ok(assemble(&listed.items, paths, listed.capped))
}

fn wanted(file: &Value, paths: &[String]) -> bool {
    paths.is_empty()
        || paths.iter().any(|path| {
            file["filename"].as_str() == Some(path)
                || file["previous_filename"].as_str() == Some(path)
        })
}

/// The unified diff of `files` (those in `paths`, when given).
fn assemble(files: &[Value], paths: &[String], capped: bool) -> Diff {
    let mut diff = Diff {
        from_files: true,
        capped,
        ..Diff::default()
    };
    for file in files.iter().filter(|file| wanted(file, paths)) {
        let name = file["filename"].as_str().unwrap_or_default();
        let status = file["status"].as_str().unwrap_or_default();
        let old = file["previous_filename"].as_str().unwrap_or(name);
        let Some(patch) = file["patch"].as_str() else {
            if status == "renamed" && file["changes"].as_u64() == Some(0) {
                // A pure rename has no patch; Git writes it as rename records.
                diff.text.push_str(&format!(
                    "diff --git {} {}\nsimilarity index 100%\nrename from {}\nrename to {}\n",
                    quoted("a/", old),
                    quoted("b/", name),
                    quoted("", old),
                    quoted("", name),
                ));
            } else {
                diff.files_without_patch
                    .push(json!({"filename": name, "status": status}));
            }
            continue;
        };
        diff.text.push_str(&format!(
            "diff --git {} {}\n",
            quoted("a/", old),
            quoted("b/", name)
        ));
        let from = if status == "added" {
            "/dev/null".to_owned()
        } else {
            quoted("a/", old)
        };
        let to = if status == "removed" {
            "/dev/null".to_owned()
        } else {
            quoted("b/", name)
        };
        diff.text
            .push_str(&format!("--- {from}\n+++ {to}\n{patch}\n"));
    }
    diff.paths_not_found = paths
        .iter()
        .filter(|path| {
            !files
                .iter()
                .any(|file| wanted(file, std::slice::from_ref(path)))
        })
        .cloned()
        .collect();
    diff
}

/// `prefix` and `path` as a diff header names them: in double quotes with C-style escapes
/// when the path has a control character, a quote or a backslash, as Git writes them
/// (UTF-8 is left as is, like Git with `core.quotePath` off).
fn quoted(prefix: &str, path: &str) -> String {
    if !path
        .chars()
        .any(|c| c.is_ascii_control() || c == '"' || c == '\\')
    {
        return format!("{prefix}{path}");
    }
    let mut out = String::from("\"");
    out.push_str(prefix);
    for c in path.chars() {
        match c {
            '\u{7}' => out.push_str("\\a"),
            '\u{8}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\u{b}' => out.push_str("\\v"),
            '\u{c}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c.is_ascii_control() => out.push_str(&format!("\\{:03o}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assembles_patches_and_lists_missing_ones() {
        let files = vec![
            json!({"filename": "a.rs", "status": "modified", "changes": 2, "patch": "@@ -1 +1 @@\n-x\n+y"}),
            json!({"filename": "new.rs", "status": "added", "changes": 1, "patch": "@@ -0,0 +1 @@\n+z"}),
            json!({"filename": "big.bin", "status": "modified", "changes": 9}),
            json!({"filename": "moved.rs", "previous_filename": "old.rs", "status": "renamed", "changes": 0}),
        ];
        let diff = assemble(&files, &[], false);
        assert!(diff
            .text
            .starts_with("diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@"));
        assert!(diff.text.contains("--- /dev/null\n+++ b/new.rs"));
        assert_eq!(
            diff.files_without_patch,
            [json!({"filename": "big.bin", "status": "modified"})]
        );
        let paths = vec!["old.rs".to_owned(), "new.rs".to_owned(), "nope".to_owned()];
        let diff = assemble(&files, &paths, false);
        assert!(!diff.text.contains("a.rs b/a.rs"));
        assert_eq!(diff.paths_not_found, ["nope"]);
        // A pure rename, asked for by its old name, is in the diff as Git writes it.
        assert!(
            diff.text.contains(
                "diff --git a/old.rs b/moved.rs\nsimilarity index 100%\n\
                 rename from old.rs\nrename to moved.rs\n"
            ),
            "{}",
            diff.text
        );
        assert!(diff.files_without_patch.is_empty());
    }

    #[test]
    fn header_paths_are_quoted_like_git() {
        let files = vec![
            json!({"filename": "tab\tname.txt", "status": "added", "patch": "@@ -0,0 +1 @@\n+x"}),
            json!({"filename": "to\"q\".rs", "previous_filename": "line\nbreak\\x\u{1}.rs",
                   "status": "renamed", "changes": 0}),
            json!({"filename": "café.rs", "status": "modified", "patch": "@@ -1 +1 @@\n-a\n+b"}),
        ];
        let text = assemble(&files, &[], false).text;
        assert!(
            text.contains(
                "diff --git \"a/tab\\tname.txt\" \"b/tab\\tname.txt\"\n\
                 --- /dev/null\n+++ \"b/tab\\tname.txt\"\n"
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "diff --git \"a/line\\nbreak\\\\x\\001.rs\" \"b/to\\\"q\\\".rs\"\n\
                 similarity index 100%\n\
                 rename from \"line\\nbreak\\\\x\\001.rs\"\n\
                 rename to \"to\\\"q\\\".rs\"\n"
            ),
            "{text}"
        );
        assert!(text.contains("diff --git a/café.rs b/café.rs\n--- a/café.rs\n"));
    }
}
