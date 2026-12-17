// SPDX-License-Identifier: MIT OR Apache-2.0

//! Request budgets for the review service on a ~200-file pull request.
//!
//! Every request goes through the real `Auth::protect` gate (`ReviewFixture`),
//! so the counts include the user-side and backend-side GitHub authorization
//! the gate performs as well as whatever the service does after it. GitHub
//! requests are counted by route and credential side from the mock's request
//! log; git work is counted as `GitMetrics` deltas on the serving replica.
//!
//! Each phase is asserted with exact equality, so any extra GitHub request or
//! git subprocess fails the test. The tables next to each test keep the
//! baseline from before the request-scoped authorization proof and the
//! committed-comparison memo (090bafb33, plan note `t3-baseline`) beside the
//! current budget.

use crate::{
    fixtures::git,
    nats_auth::fixture::{body, call},
    nats_reviews::fixture::{machine_headers, Replica, ReviewFixture},
};
use axum::http::{HeaderMap, Method, StatusCode};
use serde_json::{json, Value};
use std::{collections::BTreeMap, fmt, sync::atomic::Ordering};

const GENERATED_FILES: usize = 200;
/// Files the base fixture already changes (edit, rename, delete, add, binary, large).
const FIXTURE_FILES: usize = 6;
const COMPARE: &str = "/review/api/compare?owner=owner&repo=repo&base=main&head=feature%2Fname";

/// GitHub and git work attributed to one measured phase.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
struct Counts {
    /// Requests by `"{side} {METHOD} {route template}"`.
    github: BTreeMap<String, u64>,
    /// git subprocesses the service spawned (`GitMetrics.commands`).
    git_commands: u64,
    /// git fetches the service ran (`GitMetrics.fetches`).
    git_fetches: u64,
    /// Smart-HTTP requests the git remote received.
    git_http: u64,
}

impl Counts {
    fn github_total(&self) -> u64 {
        self.github.values().sum()
    }
    fn add(&mut self, other: &Counts) {
        for (route, count) in &other.github {
            *self.github.entry(route.clone()).or_default() += count;
        }
        self.git_commands += other.git_commands;
        self.git_fetches += other.git_fetches;
        self.git_http += other.git_http;
    }
}

impl fmt::Display for Counts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "  github total: {}", self.github_total())?;
        for (route, count) in &self.github {
            writeln!(f, "    {count:>5}  {route}")?;
        }
        writeln!(
            f,
            "  git commands: {}, git fetches: {}, git smart-http: {}",
            self.git_commands, self.git_fetches, self.git_http
        )
    }
}

// One GitHub authorization: repository metadata, ref resolution, commit verification.
const USER_AUTH: [&str; 3] = [
    "user GET /repos/{owner}/{repo}",
    "user GET /repos/{owner}/{repo}/commits/{ref}",
    "user POST /graphql VerifyCommit",
];
const BACKEND_AUTH: [&str; 3] = [
    "backend GET /repos/{owner}/{repo}",
    "backend GET /repos/{owner}/{repo}/commits/{ref}",
    "backend POST /graphql VerifyCommit",
];

/// Builds the exact counts a phase must produce.
fn expected(routes: &[&[&str]], git_commands: u64, git_fetches: u64, git_http: u64) -> Counts {
    let mut github = BTreeMap::new();
    for route in routes.iter().flat_map(|group| group.iter()) {
        *github.entry((*route).to_owned()).or_default() += 1;
    }
    Counts {
        github,
        git_commands,
        git_fetches,
        git_http,
    }
}

fn assert_counts(title: &str, actual: &Counts, expected: &Counts) {
    assert_eq!(
        actual, expected,
        "{title}: request budget changed\nactual:\n{actual}expected:\n{expected}"
    );
}

#[derive(Clone, Copy)]
struct Mark {
    github: usize,
    commands: u64,
    fetches: u64,
    git_http: u64,
}

/// Takes before/after readings of the shared GitHub mock and one replica's git metrics.
struct Meter<'a> {
    fixture: &'a ReviewFixture,
    replica: &'a Replica,
}

impl<'a> Meter<'a> {
    fn new(fixture: &'a ReviewFixture, replica: &'a Replica) -> Self {
        Self { fixture, replica }
    }
    fn mark(&self) -> Mark {
        let metrics = &self.replica.service.git.metrics;
        Mark {
            github: self.fixture.auth.state.log.lock().unwrap().len(),
            commands: metrics.commands.load(Ordering::SeqCst),
            fetches: metrics.fetches.load(Ordering::SeqCst),
            git_http: self.fixture.auth.git.state.git_calls.load(Ordering::SeqCst),
        }
    }
    fn since(&self, mark: Mark) -> Counts {
        let now = self.mark();
        let mut github = BTreeMap::new();
        for request in &self.fixture.auth.state.log.lock().unwrap()[mark.github..now.github] {
            *github.entry(request.route()).or_default() += 1;
        }
        Counts {
            github,
            git_commands: now.commands - mark.commands,
            git_fetches: now.fetches - mark.fetches,
            git_http: now.git_http - mark.git_http,
        }
    }
    async fn measure<T>(&self, work: impl std::future::Future<Output = T>) -> (T, Counts) {
        let mark = self.mark();
        let value = work.await;
        (value, self.since(mark))
    }
}

/// A `ReviewFixture` whose `feature/name` head also adds `GENERATED_FILES` files.
async fn large_pull_request() -> (ReviewFixture, String) {
    let f = ReviewFixture::new().await;
    let checkout = &f.auth.git.checkout;
    let dir = checkout.join("generated");
    tokio::fs::create_dir_all(&dir).await.unwrap();
    for index in 0..GENERATED_FILES {
        let text = format!("generated file {index}\nsecond line\nthird line\n");
        tokio::fs::write(dir.join(format!("file-{index:03}.txt")), text)
            .await
            .unwrap();
    }
    git(checkout, &["add", "."]).await;
    git(checkout, &["commit", "-m", "add generated files"]).await;
    f.auth.git.push().await;
    let head = git(checkout, &["rev-parse", "HEAD"]).await;
    (f, head)
}

async fn send(
    replica: &Replica,
    method: Method,
    path: &str,
    headers: HeaderMap,
    data: Option<Value>,
) -> Value {
    let response = call(&replica.app, method, path, &headers, data).await;
    let status = response.status();
    let value = body(response).await;
    assert_eq!(status, StatusCode::OK, "{path}: {value}");
    value
}

async fn compare(f: &ReviewFixture, replica: &Replica) -> Value {
    send(replica, Method::GET, COMPARE, f.alice.read(), None).await
}

async fn file(f: &ReviewFixture, replica: &Replica, comparison: &Value, entry: &Value) -> Value {
    let request = json!({"snapshot": comparison["snapshot"], "file": entry});
    send(
        replica,
        Method::POST,
        "/review/api/file",
        f.alice.write(),
        Some(request),
    )
    .await
}

fn path(entry: &Value) -> String {
    entry["new_path"]
        .as_str()
        .or_else(|| entry["old_path"].as_str())
        .unwrap()
        .to_owned()
}

fn report(title: &str, counts: &Counts) {
    eprintln!("== request_budget: {title}\n{counts}");
}

/// Groups warm per-file counts; each group lists how many files produced it.
fn report_warm(warm: &[(String, Counts)]) -> BTreeMap<Counts, Vec<String>> {
    let mut total = Counts::default();
    let mut groups: BTreeMap<Counts, Vec<String>> = BTreeMap::new();
    for (path, counts) in warm {
        total.add(counts);
        groups.entry(counts.clone()).or_default().push(path.clone());
    }
    report(&format!("warm files total ({} files)", warm.len()), &total);
    for (counts, paths) in &groups {
        let shown: Vec<_> = paths.iter().take(3).map(String::as_str).collect();
        let title = format!("warm per file x{} (e.g. {})", paths.len(), shown.join(", "));
        report(&title, counts);
    }
    groups
}

// Browser workload on 206 files. One GitHub authorization is 3 requests:
// GET /repos/{o}/{r}, GET .../commits/{ref} and GraphQL VerifyCommit; "auth"
// counts those triples. fetches and smart-http are 0 after the cold compare.
//
// The cold compare is measured as one blocking response: the fixture's
// `Limits::prepare_wait` (120 s) outlasts the clone, so the request joins the detached
// clone job instead of answering `503 preparing` and being retried. With the production
// 3 s wait a large cold clone would show as `preparing` retries, each repeating the auth.
//
//                              BASELINE (090bafb33)               NOW (request proof + memo)
//   phase                      GitHub user | backend   git cmds   GitHub user | backend   git cmds
//   cold compare               3 (1 auth)  | 8 (2 auth   12       3 (1 auth)  | 5 (1 auth   14
//                                     + ListHeads + pulls)              + ListHeads + pulls)
//   cold first file (added)    3 (1 auth)  | 6 (2 auth)  13       3 (1 auth)  | 3 (1 auth)   8
//   warm added/deleted  x201   3 (1 auth)  | 6 (2 auth)  13       3 (1 auth)  | 3 (1 auth)   8
//   warm edit/rename    x2     3 (1 auth)  | 6 (2 auth)  15       3 (1 auth)  | 3 (1 auth)  10
//   warm binary/large   x2     3 (1 auth)  | 6 (2 auth)  11       3 (1 auth)  | 3 (1 auth)   6
//   warm total (205 files)     615         | 1230      2665       615         | 615       1640
//
// The cold compare's two extra git commands since the shared cache are the
// published-reachability checks (for-each-ref --contains) on the base and head branch tips.
//
// Baseline warm git per file = ensure_commits 6 (rev-parse + for-each-ref
// --contains per SHA) + merge-base --all 1 + committed_files 4 + file content
// 0/2/4 (cat-file per side). Now the service reuses the gate's backend
// authorization, and the committed-comparison memo (hit only after
// ensure_commits succeeds) drops the merge-base and listing commands.
#[tokio::test]
async fn browser_compare_then_every_file() {
    let (f, head) = large_pull_request().await;
    let meter = Meter::new(&f, &f.a);

    let (comparison, cold_compare) = meter.measure(compare(&f, &f.a)).await;
    assert_eq!(comparison["snapshot"]["head_sha"], head);
    let files = comparison["files"].as_array().unwrap();
    assert_eq!(files.len(), GENERATED_FILES + FIXTURE_FILES);
    report("cold compare", &cold_compare);
    assert_counts(
        "cold compare",
        &cold_compare,
        &expected(
            &[
                &USER_AUTH,
                &BACKEND_AUTH,
                &[
                    "backend POST /graphql ListHeads",
                    "backend GET /repos/{owner}/{repo}/pulls",
                ],
            ],
            14,
            1,
            3,
        ),
    );

    let (_, cold_file) = meter.measure(file(&f, &f.a, &comparison, &files[0])).await;
    report(
        &format!("cold first file ({})", path(&files[0])),
        &cold_file,
    );
    assert_eq!(path(&files[0]), "added.txt");
    assert_counts(
        "cold first file",
        &cold_file,
        &expected(&[&USER_AUTH, &BACKEND_AUTH], 8, 0, 0),
    );

    let mut warm = Vec::new();
    for entry in &files[1..] {
        let (_, counts) = meter.measure(file(&f, &f.a, &comparison, entry)).await;
        warm.push((path(entry), counts));
    }
    let groups = report_warm(&warm);
    for (path, counts) in &warm {
        // ensure_commits 6 + cat-file per side that has content.
        let git_commands = match path.as_str() {
            "edit.txt" | "renamed.txt" => 10,
            "binary.bin" | "large.txt" => 6,
            _ => 8,
        };
        assert_counts(
            &format!("warm file {path}"),
            counts,
            &expected(&[&USER_AUTH, &BACKEND_AUTH], git_commands, 0, 0),
        );
    }
    // Every generated file is a plain text addition, so they must all cost the same.
    let generated: Vec<_> = groups
        .iter()
        .filter(|(_, paths)| paths.iter().any(|p| p.starts_with("generated/")))
        .collect();
    assert_eq!(generated.len(), 1, "generated files differ in cost");
}

// The machine url rows' two extra git commands since the shared cache are the
// published-reachability checks (for-each-ref --contains) on the base and head branch tips,
// which every named-branch read now makes. The cold compare above pays the same two.
//
// Warm routes run right after one browser compare on the same replica; the
// cold machine url is a fresh replica (1 fetch, 3 smart-http; others 0).
//
//                              BASELINE (090bafb33)                       NOW
//   route                      GitHub user | backend           git cmds   GitHub user | backend          git cmds
//   machine url, cold replica  0           | 8 (2 auth           12       0           | 5 (1 auth          14
//                                            + ListHeads + pulls)                       + ListHeads + pulls)
//   api/snapshot               3 (1 auth)  | 6 (2 auth)          11       3 (1 auth)  | 3 (1 auth)          6
//   api/reviews/open           4 (1 auth   | 7 (2 auth           11       4 (1 auth   | 4 (1 auth           6
//                              + /repositories/{id}, both sides)          + /repositories/{id}, both sides)
//   machine url, warm replica  0           | 7 (2 auth + pulls)   8       0           | 4 (1 auth + pulls) 10
#[tokio::test]
async fn snapshot_open_and_machine_url_routes() {
    let (f, head) = large_pull_request().await;
    let url_request =
        json!({"repo":{"owner":"owner","name":"repo"},"base":"main","head":"feature/name"});

    // Replica b has served nothing yet, so its first machine url builds the clone.
    let cold = Meter::new(&f, &f.b);
    let (url, cold_url) = cold
        .measure(send(
            &f.b,
            Method::POST,
            "/review/api/machine/url",
            machine_headers(),
            Some(url_request.clone()),
        ))
        .await;
    assert_eq!(url["head_sha"], head);
    report("machine url, cold replica", &cold_url);
    assert_counts(
        "machine url, cold replica",
        &cold_url,
        &expected(
            &[
                &BACKEND_AUTH,
                &[
                    "backend POST /graphql ListHeads",
                    "backend GET /repos/{owner}/{repo}/pulls",
                ],
            ],
            14,
            1,
            3,
        ),
    );

    let meter = Meter::new(&f, &f.a);
    let comparison = compare(&f, &f.a).await;
    let snapshot = comparison["snapshot"].clone();

    let (verified, snapshot_counts) = meter
        .measure(send(
            &f.a,
            Method::POST,
            "/review/api/snapshot",
            f.alice.write(),
            Some(snapshot.clone()),
        ))
        .await;
    assert_eq!(
        verified["files"].as_array().unwrap().len(),
        GENERATED_FILES + FIXTURE_FILES
    );
    report("api/snapshot", &snapshot_counts);
    assert_counts(
        "api/snapshot",
        &snapshot_counts,
        &expected(&[&USER_AUTH, &BACKEND_AUTH], 6, 0, 0),
    );

    let (opened, open_counts) = meter
        .measure(send(
            &f.a,
            Method::POST,
            "/review/api/reviews/open",
            f.alice.write(),
            Some(snapshot),
        ))
        .await;
    assert_eq!(opened["review"]["target"], comparison["target"]);
    report("api/reviews/open", &open_counts);
    assert_counts(
        "api/reviews/open",
        &open_counts,
        &expected(
            &[
                &USER_AUTH,
                &BACKEND_AUTH,
                &[
                    "user GET /repositories/{id}",
                    "backend GET /repositories/{id}",
                ],
            ],
            6,
            0,
            0,
        ),
    );

    let (url, warm_url) = meter
        .measure(send(
            &f.a,
            Method::POST,
            "/review/api/machine/url",
            machine_headers(),
            Some(url_request),
        ))
        .await;
    assert_eq!(url["head_sha"], head);
    report("machine url, warm replica", &warm_url);
    assert_counts(
        "machine url, warm replica",
        &warm_url,
        &expected(
            &[&BACKEND_AUTH, &["backend GET /repos/{owner}/{repo}/pulls"]],
            10,
            0,
            0,
        ),
    );
}

// Replica b serves the comparison without ever running compare on it, so only the file and
// snapshot routes can fill its memo. The first request pays merge-base and the listing; later
// ones on the same replica hit the memo, at the same cost as a file after compare.
//
//   route on b                 GitHub user | backend   git cmds
//   first file (added)         3 (1 auth)  | 4 (1 auth   17       builds the clone (1 fetch,
//                                            + ListHeads)           3 smart-http), then runs
//                                                                   merge-base and the listing
//   second file (added)        3 (1 auth)  | 3 (1 auth)   8
//   api/snapshot               3 (1 auth)  | 3 (1 auth)   6
#[tokio::test]
async fn file_route_fills_the_memo_on_a_replica_that_never_compared() {
    let f = ReviewFixture::new().await;
    let comparison = compare(&f, &f.a).await;
    let entry = comparison["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["new_path"] == "added.txt")
        .unwrap()
        .clone();
    let meter = Meter::new(&f, &f.b);

    let (_, first) = meter.measure(file(&f, &f.b, &comparison, &entry)).await;
    report("replica b, first file", &first);
    assert_counts(
        "replica b, first file",
        &first,
        &expected(
            &[
                &USER_AUTH,
                &BACKEND_AUTH,
                &["backend POST /graphql ListHeads"],
            ],
            17,
            1,
            3,
        ),
    );
    let (_, second) = meter.measure(file(&f, &f.b, &comparison, &entry)).await;
    report("replica b, second file", &second);
    assert_counts(
        "replica b, second file",
        &second,
        &expected(&[&USER_AUTH, &BACKEND_AUTH], 8, 0, 0),
    );
    let (_, snapshot) = meter
        .measure(send(
            &f.b,
            Method::POST,
            "/review/api/snapshot",
            f.alice.write(),
            Some(comparison["snapshot"].clone()),
        ))
        .await;
    report("replica b, api/snapshot", &snapshot);
    assert_counts(
        "replica b, api/snapshot",
        &snapshot,
        &expected(&[&USER_AUTH, &BACKEND_AUTH], 6, 0, 0),
    );
}

// Creating a comment verifies the anchored file through the service with the gate's proof.
//
//                              BASELINE (090bafb33)               NOW
//   route                      GitHub user | backend   git cmds   GitHub user | backend   git cmds
//   comment create (added)     4 (1 auth   | 7 (2 auth   13       4 (1 auth   | 4 (1 auth    8
//                              + /repositories/{id}, both sides)          + /repositories/{id}, both sides)
#[tokio::test]
async fn comment_create_reuses_the_gate_authorization() {
    let f = ReviewFixture::new().await;
    let (comparison, _) = f.opened().await;
    let meter = Meter::new(&f, &f.a);
    let (saved, counts) = meter
        .measure(f.comment(&f.a, &f.alice, &comparison, "note"))
        .await;
    assert_eq!(saved["review"]["comments"].as_array().unwrap().len(), 1);
    report("comment create", &counts);
    assert_counts(
        "comment create",
        &counts,
        &expected(
            &[
                &USER_AUTH,
                &BACKEND_AUTH,
                &[
                    "user GET /repositories/{id}",
                    "backend GET /repositories/{id}",
                ],
            ],
            8,
            0,
            0,
        ),
    );
}
