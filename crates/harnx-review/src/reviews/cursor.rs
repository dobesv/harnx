// SPDX-License-Identifier: MIT OR Apache-2.0

//! Marks what has been submitted on a review, so that a reader that polls can tell when there is
//! something new.

use super::model::ReviewDoc;
use sha2::{Digest, Sha256};

const CURSOR_BYTES: usize = 16;

/// A digest of the review's generation and how many submits that has had, as 32 lowercase hex
/// characters. Every submit gives a new one, also when it selects what an earlier one did. Nothing
/// else in a generation changes it, not even a reviewer who withdraws a submit by adding a comment,
/// or by editing or deleting a submitted one.
pub fn cursor(doc: &ReviewDoc) -> String {
    let mut digest = Sha256::new();
    // First and of fixed length, so no two different reviews hash the same bytes.
    digest.update(doc.submits.to_be_bytes());
    digest.update(&doc.generation);
    digest
        .finalize()
        .iter()
        .take(CURSOR_BYTES)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reviews::model::test_support;
    use serde_json::json;

    #[test]
    fn each_submit_and_each_generation_has_its_own_cursor() {
        let first = test_support::doc();
        let mut submitted = first.clone();
        submitted.submits = 1;
        let mut again = first.clone();
        again.submits = 2;
        let mut reopened = first.clone();
        reopened.generation = "h".into();
        let cursors = [first, submitted, again, reopened].map(|doc| cursor(&doc));
        let distinct: std::collections::BTreeSet<_> = cursors.iter().collect();
        assert_eq!(distinct.len(), cursors.len());
        for cursor in &cursors {
            let hex = |b| matches!(b, b'0'..=b'9' | b'a'..=b'f');
            assert!(cursor.len() == 32 && cursor.bytes().all(hex), "{cursor}");
        }
    }

    /// Reviewers disappear from the document when they withdraw a submit.
    #[test]
    fn who_is_ready_does_not_matter() {
        let before = test_support::doc();
        let mut after = before.clone();
        let author = json!({"kind": "github", "github_user_id": 5, "login": "five"});
        let ready = json!({"author": author, "selected": [{"id": "c1", "content_version": 1}]});
        let ready = serde_json::from_value(ready).unwrap();
        after.reviewers.as_mut().unwrap().insert(5, ready);
        assert_eq!(cursor(&before), cursor(&after));
    }
}
