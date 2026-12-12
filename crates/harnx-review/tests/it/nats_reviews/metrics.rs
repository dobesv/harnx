// SPDX-License-Identifier: MIT OR Apache-2.0

use super::fixture::{Replica, ReviewFixture};
use axum::http::{header, Method, StatusCode};
use serde_json::Value;
use std::sync::atomic::Ordering;

async fn metrics(f: &ReviewFixture, replica: &Replica) -> [u64; 3] {
    let response = f
        .request(
            replica,
            Method::GET,
            "/review/metrics",
            Default::default(),
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/plain; charset=utf-8"
    );
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let text = response.text().await.unwrap();
    assert!(
        text.ends_with('\n'),
        "Prometheus exposition requires final newline"
    );
    let lines: Vec<_> = text.lines().collect();
    assert_eq!(lines.len(), 6, "unexpected metrics: {text}");
    let mut values = [0; 3];
    for (i, name) in [
        "harnx_review_git_commands_total",
        "harnx_review_git_fetches_total",
        "harnx_review_git_failures_total",
    ]
    .iter()
    .enumerate()
    {
        assert_eq!(lines[2 * i], format!("# TYPE {name} counter"));
        values[i] = lines[2 * i + 1]
            .strip_prefix(&format!("{name} "))
            .unwrap()
            .parse()
            .unwrap();
    }
    let git = &replica.service.git.metrics;
    assert_eq!(
        values,
        [
            git.commands.load(Ordering::SeqCst),
            git.fetches.load(Ordering::SeqCst),
            git.failures.load(Ordering::SeqCst)
        ]
    );
    values
}

#[tokio::test]
async fn http_metrics_exposes_real_compare_fetch_and_git_failure_counters_at_public_prefix() {
    let f = ReviewFixture::new().await;
    assert_eq!(metrics(&f, &f.a).await, [0, 0, 0]);
    f.compare(&f.a, &f.alice).await;
    let compared = metrics(&f, &f.a).await;
    assert!(compared[0] > 0, "comparison must execute Git commands");
    assert!(compared[1] > 0, "cold comparison must fetch");
    assert_eq!(
        metrics(&f, &f.a).await,
        compared,
        "scraping must not execute Git"
    );
    let failed = f
        .request(
            &f.a,
            Method::GET,
            "/review/api/compare?owner=owner&repo=repo&base=main&head=does-not-exist",
            f.alice.read(),
            None,
        )
        .await;
    assert_eq!(failed.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        failed.json::<Value>().await.unwrap()["error"],
        "ref_unavailable"
    );
    let after_failure = metrics(&f, &f.a).await;
    assert!(after_failure[0] > compared[0]);
    assert!(after_failure[1] >= compared[1]);
    assert!(
        after_failure[2] > compared[2],
        "failed Git resolution must increment failures"
    );
    assert_eq!(
        metrics(&f, &f.b).await,
        [0, 0, 0],
        "counters belong to serving replica, not shared NATS"
    );
}
