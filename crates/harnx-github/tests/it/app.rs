// SPDX-License-Identifier: MIT OR Apache-2.0

//! GitHub App credentials: installation lookup, token minting and their caches, under a
//! non-default API base with a path prefix.

use crate::mock::{json, minted, reply, Mock, Recorder};
use axum::http::{Method, StatusCode};
use harnx_github::{Bucket, ClientOptions, Credential, Error, RepoContext};
use serde_json::json as value;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

const ID: u64 = 42;
const BY_NAME: RepoContext<'static> = RepoContext::ByName {
    owner: "acme",
    name: "repo",
};
const LOOKUP: &str = "/prefix/repos/acme/repo/installation";
const BY_ID: &str = "/prefix/repositories/42/installation";

fn mint_path(installation: u64) -> String {
    format!("/prefix/app/installations/{installation}/access_tokens")
}

/// Installation 7 for `acme/repo` (by name or id); tokens live `seconds`.
fn github_app(seconds: i64) -> impl Fn(&crate::mock::Hit) -> axum::response::Response {
    let serial = AtomicUsize::new(0);
    move |hit| {
        assert!(hit.headers["authorization"]
            .to_str()
            .unwrap()
            .starts_with("Bearer ey"));
        match (hit.method.clone(), hit.path.as_str()) {
            (Method::GET, LOOKUP | BY_ID) => json(StatusCode::OK, value!({"id": 7})),
            (Method::POST, path) if path == mint_path(7) => {
                minted(7, serial.fetch_add(1, Ordering::SeqCst), seconds)
            }
            _ => reply(StatusCode::NOT_FOUND, &[], ""),
        }
    }
}

#[tokio::test]
async fn a_prefixed_api_base_is_kept_for_lookup_and_mint() {
    let mock = Mock::start(github_app(3600)).await;
    let github = mock.app(mock.options("/prefix"));
    let credential = github.scoped_credential(BY_NAME).await.unwrap();
    assert_eq!(credential.secret().expose(), "ghs_7_0");
    assert_eq!(credential.installation(), Some(7));
    assert_eq!(credential.bucket(), Bucket::Installation(7));
    assert_eq!(mock.paths(), [LOOKUP.to_owned(), mint_path(7)]);
}

#[tokio::test]
async fn installation_lookup_follows_redirects_by_default() {
    let mock = Mock::start(|hit| match hit.path.as_str() {
        "/prefix/repos/acme/old/installation" => {
            reply(StatusCode::MOVED_PERMANENTLY, &[("location", LOOKUP)], "")
        }
        LOOKUP => json(StatusCode::OK, value!({"id": 7})),
        _ => minted(7, 0, 3600),
    })
    .await;
    let github = mock.app(mock.options("/prefix"));
    let old = RepoContext::ByName {
        owner: "acme",
        name: "old",
    };
    github.scoped_credential(old).await.unwrap();
    assert_eq!(
        mock.paths(),
        [
            "/prefix/repos/acme/old/installation".to_owned(),
            LOOKUP.to_owned(),
            mint_path(7)
        ]
    );
}

#[tokio::test]
async fn a_confirmed_binding_skips_lookup_and_mint_and_401_still_evicts_and_retries() {
    let mock = Mock::start(github_app(3600)).await;
    let github = mock.app(mock.options("/prefix"));
    let credential = github.scoped_credential(BY_NAME).await.unwrap();
    github.confirm_installation(&credential, ID, "Acme", "Repo");
    let again = github.scoped_credential(BY_NAME).await.unwrap();
    let by_id = github
        .scoped_credential(RepoContext::ById(ID))
        .await
        .unwrap();
    assert_eq!(again.secret().expose(), "ghs_7_0");
    assert_eq!(by_id.secret().expose(), "ghs_7_0");
    assert_eq!(mock.paths(), [LOOKUP.to_owned(), mint_path(7)], "cached");

    let attempts = AtomicUsize::new(0);
    let token = github
        .with_credential(None, RepoContext::ById(ID), |credential| {
            let first = attempts.fetch_add(1, Ordering::SeqCst) == 0;
            async move {
                if first {
                    return Err(Error::Unauthorized);
                }
                Ok(credential.secret().expose().to_owned())
            }
        })
        .await
        .unwrap();
    assert_eq!(token, "ghs_7_1", "the rejected token was replaced");
    assert_eq!(mock.count(LOOKUP) + mock.count(BY_ID), 1, "binding kept");
    assert_eq!(mock.count(&mint_path(7)), 2);

    // A second 401 after the refresh ends the retries and is still a credential failure.
    attempts.store(0, Ordering::SeqCst);
    let error = github
        .with_credential(None, RepoContext::ById(ID), |_| {
            attempts.fetch_add(1, Ordering::SeqCst);
            async { Err::<(), _>(Error::Unauthorized) }
        })
        .await
        .unwrap_err();
    assert_eq!(error, Error::Unauthorized);
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_supplied_credential_never_touches_the_backend() {
    let mock = Mock::start(github_app(3600)).await;
    let github = mock.app(mock.options("/prefix"));
    let supplied = Credential::supplied(harnx_github::Secret::new("gho_user".into()).unwrap());
    assert_eq!(supplied.bucket(), Bucket::Supplied);
    let error = github
        .with_credential(Some(&supplied), BY_NAME, |_| async {
            Err::<(), _>(Error::Unauthorized)
        })
        .await
        .unwrap_err();
    assert_eq!(error, Error::Unauthorized);
    assert!(mock.hits().is_empty());
}

#[tokio::test]
async fn a_paused_app_bucket_stops_credential_acquisition_before_any_request() {
    let mock = Mock::start(github_app(3600)).await;
    let recorder = Arc::new(Recorder::default());
    recorder.paused.lock().unwrap().push(Bucket::App);
    let github = mock.app(ClientOptions {
        policy: recorder.clone(),
        ..mock.options("/prefix")
    });
    let error = github.scoped_credential(BY_NAME).await.unwrap_err();
    assert!(
        matches!(
            error,
            Error::Paused {
                bucket: Bucket::App,
                ..
            }
        ),
        "{error:?}"
    );
    assert!(mock.hits().is_empty());
    assert_eq!(*recorder.asked.lock().unwrap(), [Bucket::App]);
}

#[tokio::test]
async fn a_429_on_mint_reaches_the_policy_for_the_app_bucket() {
    let mock = Mock::start(|hit| match hit.path.as_str() {
        LOOKUP => json(StatusCode::OK, value!({"id": 7})),
        _ => reply(StatusCode::TOO_MANY_REQUESTS, &[("retry-after", "17")], ""),
    })
    .await;
    let recorder = Arc::new(Recorder::default());
    let github = mock.app(ClientOptions {
        policy: recorder.clone(),
        ..mock.options("/prefix")
    });
    let error = github.scoped_credential(BY_NAME).await.unwrap_err();
    assert!(matches!(error, Error::RateLimited(t) if t.retry_after_seconds == 17));
    let seen = recorder.seen();
    assert_eq!(seen.len(), 2);
    assert!(seen.iter().all(|(bucket, _)| *bucket == Bucket::App));
    assert_eq!(seen[1].1.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(seen[1].1.throttle.unwrap().retry_after_seconds, 17);
}

#[tokio::test]
async fn concurrent_refreshes_of_one_installation_mint_once() {
    let mock = Mock::start(github_app(3600)).await;
    let github = Arc::new(mock.app(mock.options("/prefix")));
    let tasks: Vec<_> = (0..8)
        .map(|_| {
            let github = github.clone();
            tokio::spawn(async move { github.credential(RepoContext::ById(ID)).await })
        })
        .collect();
    for task in tasks {
        assert_eq!(task.await.unwrap().unwrap().expose(), "ghs_7_0");
    }
    assert_eq!(mock.count(&mint_path(7)), 1);
}

#[tokio::test]
async fn tokens_refresh_five_minutes_before_expiry() {
    // Six minutes left: reused. Four minutes left: replaced.
    let mock = Mock::start(github_app(6 * 60)).await;
    let github = mock.app(mock.options("/prefix"));
    github.credential(BY_NAME).await.unwrap();
    github.credential(BY_NAME).await.unwrap();
    assert_eq!(mock.count(&mint_path(7)), 1);

    let short = Mock::start(github_app(4 * 60)).await;
    let github = short.app(short.options("/prefix"));
    github.credential(BY_NAME).await.unwrap();
    github.credential(BY_NAME).await.unwrap();
    assert_eq!(short.count(&mint_path(7)), 2);
}

#[tokio::test]
async fn a_stale_binding_404_re_resolves_once() {
    // The repository moves from installation 7 to 8 after it was bound.
    let moved = Arc::new(AtomicUsize::new(7));
    let state = moved.clone();
    let mock = Mock::start(move |hit| {
        let installation = state.load(Ordering::SeqCst) as u64;
        match hit.path.as_str() {
            BY_ID => json(StatusCode::OK, value!({"id": installation})),
            path => {
                let id: u64 = path.split('/').nth(4).unwrap().parse().unwrap();
                minted(id, 0, 3600)
            }
        }
    })
    .await;
    let github = mock.app(mock.options("/prefix"));
    let repo = RepoContext::Repository {
        id: ID,
        owner: "acme",
        name: "repo",
    };
    let used = github
        .with_credential(
            None,
            repo,
            |c| async move { Ok::<_, Error>(c.installation()) },
        )
        .await
        .unwrap();
    assert_eq!(used, Some(7), "fresh lookups by id are bound on success");
    moved.store(8, Ordering::SeqCst);
    let calls = AtomicUsize::new(0);
    let used = github
        .with_credential(None, repo, |c| {
            calls.fetch_add(1, Ordering::SeqCst);
            async move {
                match c.installation() {
                    Some(7) => Err(Error::NotFound),
                    other => Ok(other),
                }
            }
        })
        .await
        .unwrap();
    assert_eq!(used, Some(8));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(mock.count(BY_ID), 2);
}
