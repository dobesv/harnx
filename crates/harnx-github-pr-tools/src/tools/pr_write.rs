// SPDX-License-Identifier: MIT OR Apache-2.0

//! The tools that change a pull request: `update_pull_request`,
//! `comment_on_pull_request` and `publish_pull_request_artifact`.
//!
//! Arguments are checked before any GitHub request. Each write is sent once and never
//! retried after an unclear failure (a transport error, a 5xx or a redirect): GitHub may
//! have applied it, so the error says the outcome is unknown and how to check. Results
//! are a fixed small summary, never an echo of the body, so a successful write can't fail
//! on reply size. Comment attribution footers come from the `github-pr-attribution`
//! middleware, not from here.

use super::{
    artifacts::artifacts_unavailable,
    fail,
    read::pull,
    rest::{Api, ApiError},
    specs::{CommentArgs, PublishArgs, UpdateArgs, MAX_GITHUB_BODY_CHARS},
    ToolDeps, ToolResult,
};
use crate::pr_ref::PrRef;
use harnx_github::{Error as GithubError, GithubResponse};
use harnx_toolset::ToolInvokeError;
use reqwest::{
    header::{HeaderMap, LOCATION},
    Method, StatusCode,
};
use serde_json::{json, Map, Value};

mod checks;

use checks::{check_artifact_body, check_artifact_name, check_commit_oid, check_github_body};

/// The most of GitHub's error text an error message quotes.
const MAX_GITHUB_MESSAGE_CHARS: usize = 1000;
/// The most of a redirect's `Location` an error message quotes.
const MAX_LOCATION_CHARS: usize = 300;

/// Which write, for wording errors.
#[derive(Clone, Copy, Debug)]
enum Write {
    Update,
    Comment,
    Artifact,
}

impl Write {
    /// What may or may not exist after an unclear failure and how to look, and the
    /// permission the write needs.
    fn wording(self) -> (&'static str, &'static str) {
        match self {
            Self::Update => (
                "the pull request may or may not have been updated; check with get_pull_request before trying again",
                "Pull requests: write",
            ),
            Self::Comment => (
                "the comment may or may not have been posted; check with list_pull_request_comments before posting again",
                "Issues: write or Pull requests: write",
            ),
            Self::Artifact => (
                "the artifact version may or may not have been published; check with list_pull_request_artifacts (commit_oid: all) before publishing again",
                "Pull requests: write",
            ),
        }
    }
}

fn invalid_request(message: impl std::fmt::Display) -> ToolInvokeError {
    fail(format!("invalid_request: {message}"))
}

/// GitHub's `message` and field `errors` from an error body, bounded.
fn github_message(body: &[u8]) -> String {
    let text = match serde_json::from_slice::<Value>(body) {
        Ok(value) => {
            let mut text = value["message"].as_str().unwrap_or_default().to_owned();
            if let Some(errors) = value["errors"].as_array().filter(|e| !e.is_empty()) {
                let errors: Vec<String> = errors
                    .iter()
                    .map(|error| match error {
                        Value::String(text) => text.clone(),
                        other => other["message"]
                            .as_str()
                            .map_or_else(|| other.to_string(), str::to_owned),
                    })
                    .collect();
                text.push_str(&format!(" ({})", errors.join("; ")));
            }
            text
        }
        Err(_) => String::from_utf8_lossy(body).into_owned(),
    };
    let text = text.trim();
    match text.char_indices().nth(MAX_GITHUB_MESSAGE_CHARS) {
        Some((cut, _)) => format!("{}…", &text[..cut]),
        None if text.is_empty() => "no message".to_owned(),
        None => text.to_owned(),
    }
}

/// An unclear failure: GitHub may have applied the write.
fn unknown(write: Write, detail: impl std::fmt::Display) -> ApiError {
    ApiError::Refused(format!(
        "github_unavailable: {detail}; {}",
        write.wording().0
    ))
}

/// The error for a status GitHub answered a write with.
fn rejected(write: Write, pr: &PrRef, response: &GithubResponse) -> ApiError {
    let (status, message) = (response.status, github_message(&response.body));
    let refused = |text: String| ApiError::Refused(text);
    match (write, status) {
        (Write::Artifact, StatusCode::NOT_FOUND) => match artifacts_unavailable(pr) {
            ToolInvokeError::Recoverable(text) => refused(format!("{text}: {message}")),
            other => refused(other.to_string()),
        },
        (Write::Artifact, StatusCode::CONFLICT) => refused(format!(
            "artifact_conflict: GitHub answered 409 Conflict: {message}; an artifact with this \
             name may already exist with another type (pass that type)"
        )),
        (Write::Artifact, StatusCode::UNPROCESSABLE_ENTITY) => refused(format!(
            "invalid_artifact_input: GitHub rejected the artifact (422): {message}"
        )),
        (_, StatusCode::NOT_FOUND) => refused(format!(
            "pr_not_accessible: GitHub answered 404 for {}: the configured GitHub credentials \
             can't see this pull request: {message}",
            pr.label()
        )),
        (_, StatusCode::FORBIDDEN) => refused(format!(
            "github_request_failed: GitHub refused the write (403 Forbidden): {message}; the \
             credential may lack {} permission. Nothing was changed",
            write.wording().1
        )),
        (_, status) if status.is_client_error() => refused(format!(
            "github_request_failed: GitHub answered {status}: {message}. Nothing was changed"
        )),
        // A redirect isn't a refusal: a proxy or a moved repository may have passed the
        // write on before answering, so the outcome is unknown like a 5xx.
        (_, status) if status.is_redirection() => unknown(
            write,
            format!(
                "GitHub answered {status}{}: {message}; the repository may have been renamed \
                 or transferred, so use the pull request's current URL",
                redirect_target(&response.headers)
            ),
        ),
        (_, status) => unknown(write, format!("GitHub answered {status}: {message}")),
    }
}

/// ` redirecting to <Location>` when the reply names a target, bounded; else empty.
fn redirect_target(headers: &HeaderMap) -> String {
    let location = headers
        .get(LOCATION)
        .and_then(|value| value.to_str().ok())
        .filter(|location| !location.is_empty());
    location.map_or_else(String::new, |location| {
        let mut shown: String = location.chars().take(MAX_LOCATION_CHARS).collect();
        if shown.len() < location.len() {
            shown.push('…');
        }
        format!(" redirecting to {shown}")
    })
}

/// Send one write and decode GitHub's JSON reply, with errors worded for the caller.
async fn send(
    api: &Api,
    write: Write,
    pr: &PrRef,
    (method, url): (Method, url::Url),
    payload: &Value,
) -> Result<(StatusCode, Value), ApiError> {
    let response = match api.write(method, url, payload).await {
        Ok(response) => response,
        // Definite: nothing was sent, or GitHub refused before acting.
        Err(
            error @ ApiError::Github(
                GithubError::Unauthorized
                | GithubError::Forbidden
                | GithubError::NotFound
                | GithubError::RateLimited(_)
                | GithubError::Paused { .. },
            ),
        ) => return Err(error),
        Err(ApiError::Github(error)) => return Err(unknown(write, error)),
        Err(error) => return Err(error),
    };
    let status = response.status;
    if !status.is_success() {
        return Err(rejected(write, pr, &response));
    }
    serde_json::from_slice(&response.body)
        .map(|value| (status, value))
        .map_err(|error| {
            unknown(
                write,
                format!("GitHub answered {status} but its reply could not be read ({error})"),
            )
        })
}

/// Ok when `pr` names a pull request the credentials can see. A 404 (an issue number, or a
/// pull request out of reach) refuses the write before anything is sent.
async fn is_pull_request(api: &Api, pr: &PrRef) -> Result<(), ApiError> {
    match pull(api, pr).await {
        Ok(_) => Ok(()),
        Err(ApiError::Github(GithubError::NotFound)) => Err(ApiError::Refused(format!(
            "pr_not_accessible: {} is not a pull request the configured GitHub credentials \
             can see (GitHub answered 404 for it); nothing was posted",
            pr.label()
        ))),
        Err(error) => Err(error),
    }
}

/// The artifact in a write reply: the object itself, or under `artifact`.
fn artifact_of(reply: Value) -> Value {
    match reply {
        Value::Object(mut object) if object.get("artifact").is_some_and(Value::is_object) => {
            object.remove("artifact").unwrap_or_default()
        }
        other => other,
    }
}

impl ToolDeps {
    pub(super) async fn update_pull_request(&self, args: UpdateArgs) -> ToolResult {
        let mut payload = Map::new();
        if let Some(title) = &args.title {
            if title.trim().is_empty() {
                return Err(invalid_request("title can't be blank"));
            }
            payload.insert("title".into(), title.as_str().into());
        }
        if let Some(body) = &args.body {
            check_github_body(body)?;
            payload.insert("body".into(), body.as_str().into());
        }
        if payload.is_empty() {
            return Err(invalid_request(
                "pass title, body or both; there is nothing to update",
            ));
        }
        let payload = Value::Object(payload);
        let target = self.target(&args, None).await?;
        let pr = &target.pr;
        let number = pr.number.to_string();
        let (_, pull) = self
            .read(&target, |api| {
                let url = api.url(pr, &["pulls", &number]);
                let payload = &payload;
                async move { send(&api, Write::Update, pr, (Method::PATCH, url), payload).await }
            })
            .await?;
        Ok(json!({
            "pull_request": pr.label(),
            "number": pull["number"],
            "title": pull["title"],
            "html_url": pull["html_url"],
            "updated_at": pull["updated_at"],
        }))
    }

    pub(super) async fn comment_on_pull_request(&self, args: CommentArgs) -> ToolResult {
        if args.body.trim().is_empty() {
            return Err(invalid_request("body is empty"));
        }
        check_github_body(&args.body)?;
        let payload = json!({"body": args.body});
        let target = self.target(&args, None).await?;
        let pr = &target.pr;
        let number = pr.number.to_string();
        let (_, comment) = self
            .read(&target, |api| {
                let url = api.url(pr, &["issues", &number, "comments"]);
                let payload = &payload;
                async move {
                    // The comments endpoint takes issue numbers too; only post on a pull request.
                    is_pull_request(&api, pr).await?;
                    send(&api, Write::Comment, pr, (Method::POST, url), payload).await
                }
            })
            .await?;
        Ok(json!({
            "pull_request": pr.label(),
            "id": comment["id"],
            "html_url": comment["html_url"],
            "created_at": comment["created_at"],
        }))
    }

    pub(super) async fn publish_artifact(&self, args: PublishArgs) -> ToolResult {
        check_artifact_name(&args.name)?;
        check_artifact_body(&args.body)?;
        check_commit_oid(args.commit_oid.as_deref())?;
        let mut payload = json!({"type": args.kind.as_str(), "body": args.body});
        if let Some(sha) = &args.commit_oid {
            payload["commit_oid"] = sha.as_str().into();
        }
        let target = self.target(&args, None).await?;
        let pr = &target.pr;
        let number = pr.number.to_string();
        let name = args.name.as_str();
        let (status, reply) = self
            .read(&target, |api| {
                let api = api.artifacts();
                let url = api.url(pr, &["pulls", &number, "artifacts", name]);
                let payload = &payload;
                async move { send(&api, Write::Artifact, pr, (Method::PUT, url), payload).await }
            })
            .await?;
        let artifact = artifact_of(reply);
        let mut result = json!({
            "pull_request": pr.label(),
            "number": artifact["number"],
            "name": artifact.get("name").cloned().unwrap_or_else(|| name.into()),
            "type": artifact.get("type").cloned().unwrap_or_else(|| args.kind.as_str().into()),
            "commit_oid": artifact["commit_oid"],
            "created": status == StatusCode::CREATED,
            "updated_at": artifact["updated_at"],
        });
        if let (Some(origin), Some(artifact_number)) =
            (self.web.origin.as_ref(), artifact["number"].as_u64())
        {
            result["html_url"] = format!(
                "{}/{}/{}/pull/{}/artifacts/{artifact_number}",
                origin.as_str().trim_end_matches('/'),
                pr.owner,
                pr.repo,
                pr.number
            )
            .into();
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_messages_are_bounded_and_carry_field_errors() {
        let body = br#"{"message":"Validation Failed","errors":[{"resource":"Artifact","code":"invalid","message":"name is invalid"},"plain"]}"#;
        assert_eq!(
            github_message(body),
            "Validation Failed (name is invalid; plain)"
        );
        assert_eq!(github_message(b""), "no message");
        let long = format!("{{\"message\":\"{}\"}}", "x".repeat(5000));
        assert!(github_message(long.as_bytes()).chars().count() <= MAX_GITHUB_MESSAGE_CHARS + 1);
    }

    #[test]
    fn a_redirect_target_is_quoted_bounded() {
        let mut headers = HeaderMap::new();
        assert_eq!(redirect_target(&headers), "");
        headers.insert(LOCATION, "https://example.test/x".parse().unwrap());
        assert_eq!(
            redirect_target(&headers),
            " redirecting to https://example.test/x"
        );
        let long = format!("https://example.test/{}", "y".repeat(1000));
        headers.insert(LOCATION, long.parse().unwrap());
        let shown = redirect_target(&headers);
        assert!(shown.ends_with('…'), "{shown}");
        assert_eq!(
            shown.chars().count(),
            " redirecting to ".len() + MAX_LOCATION_CHARS + 1
        );
    }

    #[test]
    fn write_replies_may_be_wrapped() {
        let bare = json!({"number": 3});
        assert_eq!(artifact_of(bare.clone()), bare);
        assert_eq!(
            artifact_of(json!({"artifact": {"number": 4}})),
            json!({"number": 4})
        );
    }
}
