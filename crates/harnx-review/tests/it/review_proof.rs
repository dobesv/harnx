// SPDX-License-Identifier: MIT OR Apache-2.0

//! The service reuses the auth gate's request-scoped backend authorization and memoizes
//! verified managed comparisons. These tests pin the behavior that must not change with it:
//! denials and identity mismatches still fail at the HTTP boundary, renames still go through
//! the by-name authorization, and the memo never serves local sources, rebuilt clones or
//! rewritten history incorrectly.

use crate::{
    fixtures::{git, request},
    nats_auth::fixture::{body, call, failure::Failure, protect},
    nats_reviews::fixture::{Replica, ReviewFixture},
};
use async_trait::async_trait;
use axum::http::{Method, StatusCode};
use harnx_review::{
    access::AccessMode,
    auth::{Auth, VerifiedBrowser},
    error::Result,
    http::{AccessControl, AppState, BrowserAccess},
    model::RepoName,
};
use serde_json::{json, Value};
use std::sync::{atomic::Ordering, Arc, Mutex};

const OPEN: &str = "/review/api/reviews/open";
const LOCAL_COMPARE: &str =
    "/review/api/compare?owner=owner&repo=repo&base=main&head=feature%2Fname&source=local";

fn entry<'a>(comparison: &'a Value, path: &str) -> &'a Value {
    comparison["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|file| file["new_path"] == path)
        .unwrap()
}

fn file_body(comparison: &Value, path: &str) -> Value {
    json!({"snapshot": comparison["snapshot"], "file": entry(comparison, path)})
}

async fn file_response(
    f: &ReviewFixture,
    replica: &Replica,
    comparison: &Value,
    path: &str,
) -> (StatusCode, Value) {
    let response = f
        .request(
            replica,
            Method::POST,
            "/review/api/file",
            f.alice.write(),
            Some(file_body(comparison, path)),
        )
        .await;
    let status = response.status();
    (status, response.json().await.unwrap())
}

async fn file(f: &ReviewFixture, replica: &Replica, comparison: &Value, path: &str) -> Value {
    let (status, body) = file_response(f, replica, comparison, path).await;
    assert_eq!(status, StatusCode::OK, "{path}: {body}");
    body
}

/// A fixture, its feature comparison, and that comparison's `edit.txt` file served once by
/// replica a, which warms the memo.
async fn warm_edit() -> (ReviewFixture, Value, Value) {
    let f = ReviewFixture::new().await;
    let comparison = f.compare(&f.a, &f.alice).await;
    let expected = file(&f, &f.a, &comparison, "edit.txt").await;
    (f, comparison, expected)
}

/// A fixture plus a snapshot built without opening a review, after the repository was renamed.
async fn renamed_snapshot() -> (ReviewFixture, harnx_review::model::Snapshot, Value) {
    let f = ReviewFixture::new().await;
    let comparison = f.a.service.compare(request(&f.auth.git), 42).await.unwrap();
    let snapshot = serde_json::to_value(&comparison.snapshot).unwrap();
    *f.auth.state.canonical.lock().unwrap() = "new-owner/renamed".into();
    (f, comparison.snapshot, snapshot)
}

fn git_commands(replica: &Replica) -> u64 {
    replica.service.git.metrics.commands.load(Ordering::SeqCst)
}

fn git_fetches(replica: &Replica) -> u64 {
    replica.service.git.metrics.fetches.load(Ordering::SeqCst)
}

fn assert_error(status: StatusCode, body: &Value, expected: StatusCode, code: &str) {
    assert_eq!(status, expected, "{body}");
    assert_eq!(body["error"], code, "{body}");
}

#[tokio::test]
async fn warm_file_requests_still_fail_when_user_or_backend_access_is_withdrawn() {
    let (f, comparison, expected) = warm_edit().await;
    // The memo is warm for this comparison now; access is still checked on every request.
    for flag in [&f.auth.state.user_denied, &f.auth.state.service_denied] {
        flag.store(true, Ordering::SeqCst);
        let (status, body) = file_response(&f, &f.a, &comparison, "edit.txt").await;
        assert_error(
            status,
            &body,
            StatusCode::FORBIDDEN,
            "repository_access_denied",
        );
        flag.store(false, Ordering::SeqCst);
        assert_eq!(file(&f, &f.a, &comparison, "edit.txt").await, expected);
    }
    // Last, because a revoked user token invalidates the browser session.
    f.auth.state.user_revoked.store(true, Ordering::SeqCst);
    let (status, _) = file_response(&f, &f.a, &comparison, "edit.txt").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

// The browser scrubs unsaved drafts on `repository_access_denied`, so a backend credential
// GitHub keeps rejecting must not look like the user losing access.
#[tokio::test]
async fn a_backend_credential_rejected_twice_asks_for_sign_in_instead_of_denying_access() {
    let f = ReviewFixture::new().await;
    let (comparison, saved, _) = f.saved_comment("protected saved comment").await;
    let state = &f.auth.state;
    for path in [
        "/repositories/",
        "/repos/owner/repo",
        "/commits/",
        "/graphql",
    ] {
        *state.failure.current.lock().unwrap() = Some(Failure {
            path,
            status: StatusCode::UNAUTHORIZED,
            ..Failure::forbidden(true, &[], "Bad credentials")
        });
        state.failure.calls.store(0, Ordering::SeqCst);
        let response = f
            .request(&f.a, Method::GET, &f.path(), f.alice.read(), None)
            .await;
        let status = response.status();
        let error: Value = response.json().await.unwrap();
        assert_error(
            status,
            &error,
            StatusCode::UNAUTHORIZED,
            "authentication_required",
        );
        assert!(!error.to_string().contains("Bad credentials"));
        assert_eq!(
            state.failure.calls.load(Ordering::SeqCst),
            2,
            "{path}: one retry"
        );
    }
    let (status, error) = file_response(&f, &f.a, &comparison, "edit.txt").await;
    assert_error(
        status,
        &error,
        StatusCode::UNAUTHORIZED,
        "authentication_required",
    );

    // The user's own token was never rejected: their session survives and works again as soon
    // as the backend credential does.
    *state.failure.current.lock().unwrap() = None;
    assert_eq!(f.read(&f.a, &f.alice).await, saved);

    // A 403 for the same backend credential is still a confirmed denial.
    state.service_denied.store(true, Ordering::SeqCst);
    let (status, error) = file_response(&f, &f.a, &comparison, "edit.txt").await;
    assert_error(
        status,
        &error,
        StatusCode::FORBIDDEN,
        "repository_access_denied",
    );
}

#[tokio::test]
async fn snapshot_naming_another_repository_id_is_rejected_on_file_and_snapshot_routes() {
    let f = ReviewFixture::new().await;
    let comparison = f.compare(&f.a, &f.alice).await;
    file(&f, &f.a, &comparison, "edit.txt").await;
    let mut tampered = comparison.clone();
    tampered["snapshot"]["repo"]["id"] = json!(43);
    // The gate checks the snapshot's id against the repository it authorizes, as before.
    let (status, body) = file_response(&f, &f.a, &tampered, "edit.txt").await;
    assert_error(
        status,
        &body,
        StatusCode::FORBIDDEN,
        "repository_access_denied",
    );
    let response = f
        .request(
            &f.a,
            Method::POST,
            "/review/api/snapshot",
            f.alice.write(),
            Some(tampered["snapshot"].clone()),
        )
        .await;
    let status = response.status();
    let body: Value = response.json().await.unwrap();
    assert_error(
        status,
        &body,
        StatusCode::FORBIDDEN,
        "repository_access_denied",
    );
    // A caller holding only an id for another repository can't reach the warm comparison.
    let snapshot = serde_json::from_value(comparison["snapshot"].clone()).unwrap();
    let Err(error) = f.a.service.verified_snapshot(&snapshot, 43).await else {
        panic!("another repository id reached the comparison");
    };
    assert_eq!(error.status, StatusCode::FORBIDDEN);
    assert_eq!(error.code, "repository_access_denied");
}

// The submitted name is an old one, so a matching pin would need a by-name backend probe. A pin
// naming another id is refused before that probe, so GitHub's answer for the old name (a 429,
// say) can't replace the 403.
#[tokio::test]
async fn compare_pinned_to_another_repository_id_is_refused_before_any_service_probe() {
    let (f, _, _) = renamed_snapshot().await;
    let logged = f.auth.state.log.lock().unwrap().len();
    let response = f
        .request(
            &f.a,
            Method::GET,
            "/review/api/compare?owner=owner&repo=repo&repo_id=43&base=main&head=feature%2Fname",
            f.alice.read(),
            None,
        )
        .await;
    let status = response.status();
    let body: Value = response.json().await.unwrap();
    assert_error(
        status,
        &body,
        StatusCode::FORBIDDEN,
        "repository_access_denied",
    );
    // Only the gate's authorization (one triple per side) reached GitHub.
    let log = f.auth.state.log.lock().unwrap();
    let backend = log[logged..].iter().filter(|entry| entry.backend).count();
    assert_eq!(backend, 3, "{:?}", &log[logged..]);
}

/// A misbehaving gate: it runs the real `Auth` authorization, so the proof is genuine and
/// issued by `auth`, but for `reference` instead of the ref the route asked about. No real
/// route does this (see `Service::backend_repository`); this stands in for a future one that
/// gets it wrong.
struct WrongRefGate {
    auth: Arc<Auth>,
    reference: String,
    /// Refs the routes asked for and refs the issued proofs cover.
    seen: Mutex<Vec<(Option<String>, Option<String>)>>,
}
#[async_trait]
impl AccessControl for WrongRefGate {
    async fn browser_access(
        &self,
        browser: Option<&VerifiedBrowser>,
        repo: &RepoName,
        requested_ref: Option<&str>,
    ) -> Result<BrowserAccess> {
        let access = AccessMode::OAuth(self.auth.clone())
            .browser_access(browser, repo, Some(&self.reference))
            .await?;
        let BrowserAccess::Proven(proof) = &access else {
            panic!("Auth returned no proof");
        };
        self.seen.lock().unwrap().push((
            requested_ref.map(str::to_owned),
            proof.reference().map(str::to_owned),
        ));
        Ok(access)
    }
}

// The service only reuses a proof for the exact ref it would probe. A proof the gate issued
// for another commit is refused with today's 403 on the file and snapshot routes, even though
// the memo is warm for the requested comparison, and nothing past the gate runs.
#[tokio::test]
async fn proof_for_another_ref_is_refused_at_the_http_boundary() {
    let (f, comparison, _) = warm_edit().await;
    let base = comparison["snapshot"]["base_sha"]
        .as_str()
        .unwrap()
        .to_owned();
    let head = comparison["snapshot"]["head_sha"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(base, head);
    let gate = Arc::new(WrongRefGate {
        auth: f.a.auth.clone(),
        reference: base.clone(),
        seen: Mutex::default(),
    });
    let app = protect(
        f.a.auth.clone(),
        "/review",
        harnx_review::http::router(AppState::new(f.a.service.clone(), gate.clone())),
    );
    let commands = git_commands(&f.a);
    let fetches = git_fetches(&f.a);
    let logged = f.auth.state.log.lock().unwrap().len();
    let requests = [
        ("/review/api/file", file_body(&comparison, "edit.txt")),
        ("/review/api/snapshot", comparison["snapshot"].clone()),
    ];
    for (path, data) in requests {
        let response = call(&app, Method::POST, path, &f.alice.write(), Some(data)).await;
        let status = response.status();
        let body = body(response).await;
        assert_error(
            status,
            &body,
            StatusCode::FORBIDDEN,
            "repository_access_denied",
        );
        let text = body.to_string();
        assert!(
            !text.contains("edit.txt") && !text.contains("files"),
            "{text}"
        );
    }
    // Both proofs were real and for the base commit, while the routes asked about the head.
    let seen = gate.seen.lock().unwrap().clone();
    assert_eq!(
        seen,
        vec![(Some(head.clone()), Some(base.clone())); 2],
        "the gate didn't swap the ref"
    );
    // The service stopped at the proof: no clone, git or memo work, and no backend probe of
    // its own beyond the gate's one authorization per request.
    assert_eq!(git_commands(&f.a), commands);
    assert_eq!(git_fetches(&f.a), fetches);
    let log = f.auth.state.log.lock().unwrap();
    let backend = log[logged..].iter().filter(|entry| entry.backend).count();
    assert_eq!(backend, 2 * 3, "{:?}", &log[logged..]);
}

#[tokio::test]
async fn open_accepts_a_redirecting_rename_and_keeps_the_snapshot_url() {
    let (f, pinned, snapshot) = renamed_snapshot().await;
    let logged = f.auth.state.log.lock().unwrap().len();
    let opened = f
        .json(&f.a, Method::POST, OPEN, f.alice.write(), Some(snapshot))
        .await;
    let url = url::Url::parse(opened["review"]["url"].as_str().unwrap()).unwrap();
    assert_eq!(
        url.path(),
        format!(
            "/review/owner/repo/compare/{}...{}",
            pinned.base_sha, pinned.head_sha
        )
    );
    let query: std::collections::HashMap<_, _> = url.query_pairs().collect();
    assert_eq!(query.get("repo_id").unwrap(), "42");
    assert_eq!(query.get("merge_base_sha").unwrap(), &pinned.merge_base_sha);
    // The stored repository is the canonical one the gate authorized, not the submitted name.
    assert_eq!(
        opened["review"]["repository"]["name"],
        json!({"owner": "new-owner", "name": "renamed"})
    );
    assert_eq!(opened["review"]["repository"]["id"], 42);
    // The submitted name differs from the canonical one, so the service re-authorized it.
    let log = f.auth.state.log.lock().unwrap();
    assert!(
        log[logged..]
            .iter()
            .any(|entry| entry.backend && entry.path == "/repos/owner/repo"),
        "old locator name was not re-authorized"
    );
}

#[tokio::test]
async fn open_rejects_an_old_name_that_now_resolves_to_another_repository() {
    let (f, _, snapshot) = renamed_snapshot().await;
    f.auth.state.reused_name.store(true, Ordering::SeqCst);
    let response = f
        .request(&f.a, Method::POST, OPEN, f.alice.write(), Some(snapshot))
        .await;
    let status = response.status();
    let body: Value = response.json().await.unwrap();
    assert_error(
        status,
        &body,
        StatusCode::FORBIDDEN,
        "repository_access_denied",
    );
    f.auth.state.reused_name.store(false, Ordering::SeqCst);
    *f.auth.state.canonical.lock().unwrap() = "owner/repo".into();
    assert_eq!(f.feedback().await["review_exists"], false);
}

// Local file requests always rerun merge-base and the file listing; managed ones served from
// the memo skip them. Requests alternate sources on one replica to show neither leaks into
// the other.
#[tokio::test]
async fn memo_never_serves_configured_local_sources_across_source_switches() {
    let f = ReviewFixture::new().await;
    let local = f.local_replica().await;
    let checkout = &f.auth.git.checkout;
    tokio::fs::write(checkout.join("edit.txt"), "unpublished local line\n")
        .await
        .unwrap();
    git(checkout, &["commit", "-am", "local commit"]).await;
    let local_comparison = f
        .json(&local, Method::GET, LOCAL_COMPARE, f.alice.read(), None)
        .await;
    let managed_comparison = f.compare(&local, &f.alice).await;
    assert_ne!(
        local_comparison["snapshot"]["head_sha"],
        managed_comparison["snapshot"]["head_sha"]
    );

    let mut local_costs: Vec<u64> = Vec::new();
    let mut managed_costs: Vec<u64> = Vec::new();
    let mut local_bodies = Vec::new();
    let mut managed_bodies = Vec::new();
    for _ in 0..3 {
        let before = git_commands(&local);
        local_bodies.push(file(&f, &local, &local_comparison, "edit.txt").await);
        local_costs.push(git_commands(&local) - before);
        let before = git_commands(&local);
        managed_bodies.push(file(&f, &local, &managed_comparison, "edit.txt").await);
        managed_costs.push(git_commands(&local) - before);
    }
    assert!(local_bodies.windows(2).all(|pair| pair[0] == pair[1]));
    assert!(managed_bodies.windows(2).all(|pair| pair[0] == pair[1]));
    assert_ne!(local_bodies[0], managed_bodies[0]);
    assert!(
        local_bodies[0]
            .to_string()
            .contains("unpublished local line"),
        "{}",
        local_bodies[0]
    );
    assert!(
        !managed_bodies[0]
            .to_string()
            .contains("unpublished local line"),
        "{}",
        managed_bodies[0]
    );
    // Managed requests are served from the memo the managed compare filled: ensure_commits 6
    // (rev-parse + published check per SHA) + cat-file 4. Local requests skip the published
    // check but rerun merge-base --all and the file listing every time, so they cost more and
    // never get cheaper.
    assert_eq!(local_costs, [13, 13, 13]);
    assert_eq!(managed_costs, [10, 10, 10]);
}

// Same commit ids on both sources: the configured-local checkout's HEAD is the pushed feature
// head, so a local snapshot has exactly the key the managed one filled. Only the source guard
// keeps the local request off the memo.
#[tokio::test]
async fn memo_is_not_consulted_for_a_local_source_with_the_same_commits() {
    let f = ReviewFixture::new().await;
    let local = f.local_replica().await;
    let managed_comparison = f.compare(&local, &f.alice).await;
    let local_comparison = f
        .json(&local, Method::GET, LOCAL_COMPARE, f.alice.read(), None)
        .await;
    for sha in ["base_sha", "head_sha", "merge_base_sha"] {
        assert_eq!(
            local_comparison["snapshot"][sha], managed_comparison["snapshot"][sha],
            "{sha}"
        );
    }
    assert_ne!(
        local_comparison["snapshot"]["source"],
        managed_comparison["snapshot"]["source"]
    );

    let before = git_commands(&local);
    let managed = file(&f, &local, &managed_comparison, "edit.txt").await;
    assert_eq!(
        git_commands(&local) - before,
        10,
        "managed request missed the memo"
    );
    let mut local_costs = Vec::new();
    for _ in 0..2 {
        let before = git_commands(&local);
        let body = file(&f, &local, &local_comparison, "edit.txt").await;
        local_costs.push(git_commands(&local) - before);
        assert_eq!(body, managed);
    }
    assert_eq!(local_costs, [13, 13]);
}

#[tokio::test]
async fn memo_hits_only_after_an_evicted_clone_is_rebuilt_and_rewritten_history_is_410() {
    let (f, comparison, expected) = warm_edit().await;
    let clone = f.auth.git.root.path().join("reviews-a/42");
    assert!(clone.exists());

    tokio::fs::remove_dir_all(&clone).await.unwrap();
    let fetches = git_fetches(&f.a);
    assert_eq!(file(&f, &f.a, &comparison, "edit.txt").await, expected);
    assert!(git_fetches(&f.a) > fetches, "evicted clone was not rebuilt");

    f.replace_published_history().await;
    tokio::fs::remove_dir_all(&clone).await.unwrap();
    f.auth.state.missing_ref.store(true, Ordering::SeqCst);
    for replica in [&f.a, &f.b] {
        let (status, body) = file_response(&f, replica, &comparison, "edit.txt").await;
        assert_error(status, &body, StatusCode::GONE, "snapshot_unavailable");
    }
}

#[tokio::test]
async fn viewed_response_carries_the_fenced_review_version() {
    let f = ReviewFixture::new().await;
    let (comparison, generation) = f.opened().await;
    let path = f.endpoint(&format!("/viewed?generation={generation}"));
    let viewed = f.json(&f.a, Method::GET, &path, f.alice.read(), None).await;
    assert_eq!(viewed["revision"], 0);
    assert_eq!(
        viewed["review"]["review"]["generation"],
        generation.as_str()
    );
    assert_eq!(viewed["review"], f.read(&f.a, &f.alice).await);

    let saved = f.comment(&f.a, &f.alice, &comparison, "note").await;
    let viewed = f
        .json(&f.b, Method::GET, &path, f.alice_b.read(), None)
        .await;
    assert_eq!(viewed["review"], saved);
    assert_eq!(viewed["review"], f.read(&f.b, &f.alice_b).await);
}
