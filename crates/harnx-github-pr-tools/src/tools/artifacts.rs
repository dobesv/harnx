// SPDX-License-Identifier: MIT OR Apache-2.0

//! The pull request artifact tools (`list_pull_request_artifacts`,
//! `get_pull_request_artifact`, `read_pull_request_artifact_attachment`) and the artifact
//! REST calls they share. GitHub's artifacts API is a public preview behind API version
//! `2026-03-10`; a 404 from it means this repository or pull request has no artifacts
//! (or the preview is off), which is reported as such instead of "repository unreadable".

mod attachment;

use super::{
    download::{is_attachment_url, GithubWeb},
    fail,
    output::{self, Cut, ListField},
    rest::{Api, ApiError, Paged},
    specs::{ArtifactGetArgs, ArtifactListArgs},
    ToolDeps, ToolResult,
};
use crate::pr_ref::PrRef;
use harnx_core::crypto::sha256;
use harnx_toolset::ToolInvokeError;
use reqwest::StatusCode;
use serde_json::{json, Value};
use std::collections::HashSet;
use url::Url;

/// Pages read per artifact list.
const ARTIFACT_PAGES: u32 = 20;
/// Page sizes to try: a page carries every artifact's body, up to about 2 MiB each.
const ARTIFACT_PAGE_SIZES: [u32; 5] = [100, 25, 10, 3, 1];
/// Characters that end a URL in Markdown or HTML.
const URL_END: &[char] = &['"', '\'', '<', '>', '(', ')', '[', ']', '{', '}', '`', '\\'];
/// Trailing punctuation that belongs to the sentence, not the URL.
const URL_TRAILING: &[char] = &['.', ',', ';', ':', '!', '?'];
const SCHEME: &str = "https://";

/// The artifact list, newest version per artifact for `commit_oid`; `None` on 404.
pub(super) async fn list_artifacts(
    api: &Api,
    pr: &PrRef,
    commit_oid: &str,
) -> Result<Option<Paged>, ApiError> {
    let api = api.artifacts();
    let number = pr.number.to_string();
    let mut url = api.url(pr, &["pulls", &number, "artifacts"]);
    url.query_pairs_mut().append_pair("commit_oid", commit_oid);
    let listed = api
        .paged_by(&url, None, ARTIFACT_PAGES, &ARTIFACT_PAGE_SIZES)
        .await;
    missing_as_none(listed)
}

/// One artifact (its latest version, with body); `None` on 404.
pub(super) async fn get_artifact(
    api: &Api,
    pr: &PrRef,
    artifact: u64,
) -> Result<Option<Value>, ApiError> {
    let api = api.artifacts();
    let (number, artifact) = (pr.number.to_string(), artifact.to_string());
    let mut url = api.url(pr, &["pulls", &number, "artifacts", &artifact]);
    // The envelope carries a page of old versions, each with a body: ask for one.
    url.query_pairs_mut().append_pair("per_page", "1");
    let envelope = missing_as_none(api.json(url).await)?;
    Ok(envelope.map(|mut envelope| envelope["artifact"].take()))
}

fn missing_as_none<T>(result: Result<T, ApiError>) -> Result<Option<T>, ApiError> {
    match result {
        Err(ApiError::Status { status, .. }) if status == StatusCode::NOT_FOUND => Ok(None),
        other => other.map(Some),
    }
}

pub(super) fn artifacts_unavailable(pr: &PrRef) -> ToolInvokeError {
    fail(format!(
        "artifacts_unavailable: GitHub has no artifacts endpoint for {} (404); the \
         repository may not be in the pull request artifacts preview",
        pr.label()
    ))
}

pub(super) fn artifact_not_found(pr: &PrRef, number: u64) -> ToolInvokeError {
    fail(format!(
        "artifact_not_found: {} has no artifact number {number}; list_pull_request_artifacts shows the numbers",
        pr.label()
    ))
}

/// The attachment URLs in an artifact body, in order, each once. On `origin` when known;
/// without one, on any HTTPS host.
///
/// One pass: each URL token runs to whitespace or a delimiter, and the scan resumes after
/// it, so a `https://` inside a token isn't rescanned (bodies are untrusted and can be
/// megabytes of them).
pub(super) fn attachment_urls(body: &str, origin: Option<&Url>) -> Vec<String> {
    let mut urls: Vec<String> = Vec::new();
    let mut seen = HashSet::new();
    let mut from = 0;
    while let Some(found) = body[from..].find(SCHEME) {
        let rest = &body[from + found..];
        let end = rest
            .find(|c: char| c.is_whitespace() || URL_END.contains(&c))
            .unwrap_or(rest.len());
        from += found + end.max(SCHEME.len());
        let candidate = rest[..end].trim_end_matches(URL_TRAILING);
        let Ok(url) = Url::parse(candidate) else {
            continue;
        };
        if is_attachment_url(&url, origin.unwrap_or(&url)) && seen.insert(url.to_string()) {
            urls.push(url.into());
        }
    }
    urls
}

fn body_of(artifact: &Value) -> &str {
    artifact["body"].as_str().unwrap_or_default()
}

/// An artifact's fields without its body.
fn artifact_entry(artifact: &Value, origin: Option<&Url>) -> Value {
    let body = body_of(artifact);
    json!({
        "number": artifact["number"],
        "name": artifact["name"],
        "type": artifact["type"],
        "commit_oid": artifact["commit_oid"],
        "creator": artifact["creator"]["login"],
        "updated_by": artifact["updated_by_actor"]["login"],
        "created_at": artifact["created_at"],
        "updated_at": artifact["updated_at"],
        "body_bytes": body.len(),
        "attachment_urls": attachment_urls(body, origin),
    })
}

/// `commit_oid` checked: `current`, `all` or a full commit SHA.
fn commit_selector(commit_oid: Option<&str>) -> Result<&str, ToolInvokeError> {
    let selector = commit_oid.unwrap_or("current");
    let sha = matches!(selector.len(), 40 | 64)
        && selector
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if sha || selector == "current" || selector == "all" {
        return Ok(selector);
    }
    Err(fail(format!(
        "invalid_request: commit_oid must be current, all or a full lowercase commit SHA, got {selector:?}"
    )))
}

/// Where a body page starts, checked against the body and the digest the caller saw.
fn body_start(body: &str, digest: &str, args: &ArtifactGetArgs) -> Result<usize, ToolInvokeError> {
    let offset = usize::try_from(args.body_offset.unwrap_or(0)).unwrap_or(usize::MAX);
    if offset == 0 {
        return Ok(0);
    }
    let Some(expected) = args.expected_body_sha256.as_deref() else {
        return Err(fail(
            "invalid_request: expected_body_sha256 (body_sha256 from the first page) is required when body_offset is over 0",
        ));
    };
    if expected != digest {
        return Err(fail(format!(
            "artifact_changed: artifact {}'s body changed since body_sha256 {expected}; read it again from body_offset 0",
            args.artifact_number
        )));
    }
    if offset > body.len() || !body.is_char_boundary(offset) {
        return Err(fail(format!(
            "invalid_request: body_offset {offset} is not a character boundary within the {}-byte body; use next_body_offset",
            body.len()
        )));
    }
    Ok(offset)
}

/// Put `body[start..]` into `result`, cut on a character boundary to fit `budget`, with
/// `next_body_offset` where the cut fell.
fn fit_body(
    result: &mut Value,
    body: &str,
    start: usize,
    budget: usize,
) -> Result<(), ToolInvokeError> {
    let rest = &body[start..];
    result["body"] = rest.into();
    result["next_body_offset"] = Value::Null;
    let whole = output::encoded_len(result);
    if whole <= budget {
        return Ok(());
    }
    result["body"] = "".into();
    // The widest offset this page can report.
    result["next_body_offset"] = body.len().into();
    result["complete"] = false.into();
    result["incomplete_reason"] = "output_budget".into();
    let base = output::encoded_len(result);
    // The smallest page holds the first character, measured as JSON escapes it (a control
    // character takes six bytes), beside the widest offset. Reserving that width keeps the
    // reported minimum enough on retry whatever offset the page ends at.
    let first = rest.chars().next().map_or("", |c| &rest[..c.len_utf8()]);
    let minimum = (base + output::escaped_len(first)).min(whole);
    let room = budget
        .checked_sub(base)
        .ok_or_else(|| output::too_small(minimum, budget))?;
    let (page, _) = output::cut(rest, room, Cut::Prefix);
    if page.is_empty() {
        return Err(output::too_small(minimum, budget));
    }
    result["next_body_offset"] = (start + page.len()).into();
    result["body"] = page.into();
    Ok(())
}

impl ToolDeps {
    pub(super) async fn list_artifacts(&self, args: ArtifactListArgs) -> ToolResult {
        let commit_oid = commit_selector(args.commit_oid.as_deref())?;
        let target = self.target(&args, args.max_output_bytes).await?;
        let pr = &target.pr;
        let listed = self
            .read(&target, |api| async move {
                list_artifacts(&api, pr, commit_oid).await
            })
            .await?
            .ok_or_else(|| artifacts_unavailable(pr))?;
        let mut result = json!({
            "pull_request": pr.label(),
            "commit_oid": commit_oid,
            "total_artifacts": listed.items.len(),
            "complete": true,
        });
        if listed.capped {
            result["complete"] = false.into();
            result["incomplete_reason"] = "page_cap".into();
        }
        let origin = self.web.origin.as_ref();
        let items = listed
            .items
            .iter()
            .map(|artifact| artifact_entry(artifact, origin))
            .collect();
        let field = ListField {
            path: &["artifacts"],
            omitted: "omitted_items",
            text: None,
            already_omitted: 0,
        };
        output::fit_list(&mut result, field, items, target.budget)?;
        Ok(result)
    }

    pub(super) async fn get_artifact(&self, args: ArtifactGetArgs) -> ToolResult {
        let target = self.target(&args, args.max_output_bytes).await?;
        let (pr, number) = (&target.pr, args.artifact_number);
        let artifact = self
            .read(&target, |api| async move {
                get_artifact(&api, pr, number).await
            })
            .await?
            .ok_or_else(|| artifact_not_found(pr, number))?;
        let body = body_of(&artifact);
        let digest = sha256(body);
        let start = body_start(body, &digest, &args)?;
        let mut result = artifact_entry(&artifact, self.web.origin.as_ref());
        result["pull_request"] = pr.label().into();
        result["body_sha256"] = digest.into();
        result["body_offset"] = start.into();
        result["complete"] = true.into();
        fit_body(&mut result, body, start, target.budget)?;
        Ok(result)
    }
}

/// The web origin attachment reads need, or the error saying how to configure it.
pub(super) fn web_origin(web: &GithubWeb) -> Result<&Url, ToolInvokeError> {
    web.origin.as_ref().ok_or_else(|| {
        fail(
            "attachments_unavailable: the GitHub API URL is not https://api.github.com and no \
             GitHub web URL is configured; set --github-web-url or HARNX_GITHUB_WEB_URL",
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attachment_urls_come_from_markdown_html_and_text() {
        let origin = Url::parse("https://github.com").unwrap();
        let body = "![shot](https://github.com/user-attachments/assets/aa-11)\n\
                    <img width=\"300\" src=\"https://github.com/user-attachments/assets/bb-22\" />\n\
                    Video: https://github.com/user-attachments/assets/cc-33.\n\
                    again https://github.com/user-attachments/assets/aa-11 and \
                    https://evil.example/user-attachments/assets/dd-44 \
                    http://github.com/user-attachments/assets/ee-55 \
                    https://github.com/o/r/blob/main/x.png";
        assert_eq!(
            attachment_urls(body, Some(&origin)),
            [
                "https://github.com/user-attachments/assets/aa-11",
                "https://github.com/user-attachments/assets/bb-22",
                "https://github.com/user-attachments/assets/cc-33",
            ]
        );
        assert_eq!(attachment_urls(body, None).len(), 4);
    }

    /// Untrusted bodies of up to 8 MiB are scanned in one pass: a run of `https://` with
    /// no delimiter, and many distinct URLs, take linear time (quadratically this would
    /// take hours).
    #[test]
    fn attachment_urls_scan_large_bodies_in_linear_time() {
        let origin = Url::parse("https://github.com").unwrap();
        let mut body = SCHEME.repeat(1 << 20);
        let urls: Vec<String> = (0..20_000)
            .map(|n| format!("https://github.com/user-attachments/assets/{n:05x}"))
            .collect();
        for url in &urls {
            body.push(' ');
            body.push_str(url);
            body.push_str(" again ");
            body.push_str(url);
        }
        let started = std::time::Instant::now();
        let found = attachment_urls(&body, Some(&origin));
        assert_eq!(found, urls);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(10),
            "{:?}",
            started.elapsed()
        );
        // A URL inside another URL's token isn't one of the artifact's links.
        let nested = "https://example.com/?next=https://github.com/user-attachments/assets/a1";
        assert!(attachment_urls(nested, Some(&origin)).is_empty());
    }

    #[test]
    fn commit_selectors() {
        assert_eq!(commit_selector(None).unwrap(), "current");
        assert_eq!(commit_selector(Some("all")).unwrap(), "all");
        let sha = "a".repeat(40);
        assert_eq!(commit_selector(Some(&sha)).unwrap(), sha);
        assert!(commit_selector(Some("main")).is_err());
        assert!(commit_selector(Some(&"A".repeat(40))).is_err());
    }

    #[test]
    fn body_pages_fit_and_continue_on_boundaries() {
        let body = "é".repeat(5000);
        let mut result = json!({"complete": true});
        fit_body(&mut result, &body, 0, 4096).unwrap();
        assert!(output::encoded_len(&result) <= 4096);
        let next = result["next_body_offset"].as_u64().unwrap() as usize;
        assert!(body.is_char_boundary(next) && next > 0 && next < body.len());
        assert_eq!(result["body"].as_str().unwrap(), &body[..next]);
        assert_eq!(result["complete"], false);
        let mut last = json!({"complete": true});
        fit_body(&mut last, &body, body.len() - 2, 4096).unwrap();
        assert_eq!(last["next_body_offset"], Value::Null);
        assert_eq!(last["body"], "é");
    }

    /// The minimum an `output_budget_too_small` error reports.
    fn reported_minimum(error: ToolInvokeError) -> usize {
        let text = error.to_string();
        text.split("result is ")
            .nth(1)
            .and_then(|rest| rest.split(' ').next())
            .and_then(|n| n.parse().ok())
            .unwrap_or_else(|| panic!("{text}"))
    }

    fn padded(pad: usize) -> Value {
        json!({"complete": true, "pad": "p".repeat(pad)})
    }

    /// The page with no body and the widest offset, which every cut page is measured against.
    fn empty_page(pad: usize, body: &str) -> Value {
        let mut empty = padded(pad);
        empty["body"] = "".into();
        empty["next_body_offset"] = body.len().into();
        empty["complete"] = false.into();
        empty["incomplete_reason"] = "output_budget".into();
        empty
    }

    /// The minimum an `output_budget_too_small` error reports is enough for the first
    /// character, even one JSON escapes to six bytes.
    #[test]
    fn a_too_small_body_budget_reports_a_minimum_that_fits() {
        let body = format!("{}\u{1}{}", "x".repeat(1000), "y".repeat(2000));
        let start = 1000;
        let budget = 4096;
        // Room for three bytes of body: a printable character would fit, U+0001 doesn't.
        let pad = budget - 3 - output::encoded_len(&empty_page(0, &body));
        let error = fit_body(&mut padded(pad), &body, start, budget).unwrap_err();
        let minimum = reported_minimum(error);
        let mut result = padded(pad);
        fit_body(&mut result, &body, start, minimum).unwrap();
        assert_eq!(result["body"], "\u{1}");
        assert_eq!(output::encoded_len(&result), minimum);
    }

    /// The minimum reserves the widest offset however short the first page's is (offset 1
    /// or 3 against the 5-digit body length), and never splits the first character.
    #[test]
    fn the_minimum_from_the_start_fits_the_first_character() {
        // Room for two bytes of body: neither U+0001 (six escaped) nor "€" (three) fits.
        for (first, len) in [("\u{1}", 1), ("€", 3)] {
            let body = format!("{first}{}", "y".repeat(10_000));
            let budget = 4096;
            let pad = budget - 2 - output::encoded_len(&empty_page(0, &body));
            let error = fit_body(&mut padded(pad), &body, 0, budget).unwrap_err();
            let minimum = reported_minimum(error);
            let mut result = padded(pad);
            fit_body(&mut result, &body, 0, minimum).unwrap();
            assert_eq!(result["body"], first);
            assert_eq!(result["next_body_offset"], len);
            assert!(output::encoded_len(&result) <= minimum, "{first:?}");
        }
    }

    #[test]
    fn a_budget_below_the_empty_page_reports_a_minimum_that_fits() {
        let body = "z".repeat(10_000);
        let budget = 4096;
        // The page without any body is already over budget.
        let pad = budget;
        let error = fit_body(&mut padded(pad), &body, 0, budget).unwrap_err();
        let minimum = reported_minimum(error);
        assert!(minimum > output::encoded_len(&empty_page(pad, &body)));
        let mut result = padded(pad);
        fit_body(&mut result, &body, 0, minimum).unwrap();
        assert_eq!(result["body"], "z");
        assert!(output::encoded_len(&result) <= minimum);
    }
}
