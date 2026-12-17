// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use harnx_blob_store::pr_watches::BranchTarget;

fn stored(number: Option<u64>, last_activity_at: DateTime<Utc>) -> StoredPrWatch {
    let now = Utc::now();
    StoredPrWatch {
        watch: PrWatch {
            version: 1,
            storage_key: "k".into(),
            session_id: "s".into(),
            agent: None,
            session_created_at: now,
            owner: "o".into(),
            repo: "r".into(),
            branch: Some(BranchTarget {
                head_owner: "o".into(),
                branch: "feature-x".into(),
                base: None,
            }),
            number,
            pr_url: number.map(|n| format!("https://github.com/o/r/pull/{n}")),
            route: serde_json::Value::Null,
            created_at: now,
            expires_at: now,
            generation: "g".into(),
            batch_seq: 0,
            pending: None,
            cursors: serde_json::Value::Null,
            last_error: None,
            last_activity_at,
            next_poll_at: now,
        },
        revision: 1,
    }
}

#[test]
fn a_watch_waiting_for_its_pull_request_never_counts_as_idle() {
    let now = Utc::now();
    let idle_after = chrono::Duration::hours(1);
    let long_ago = now - chrono::Duration::hours(2);
    let recent = now - chrono::Duration::minutes(5);
    assert_eq!(idle_count(&[stored(None, long_ago)], now, idle_after), 0);
    assert_eq!(idle_count(&[stored(Some(7), long_ago)], now, idle_after), 1);
    assert_eq!(idle_count(&[stored(Some(7), recent)], now, idle_after), 0);
    assert_eq!(
        idle_count(
            &[
                stored(None, long_ago),
                stored(Some(7), long_ago),
                stored(Some(8), recent),
            ],
            now,
            idle_after,
        ),
        1
    );
}
