// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

#[test]
fn a_full_name_needs_a_valid_owner_and_name() {
    assert_eq!(
        RepoName::parse("Owner/repo.rs"),
        Some(RepoName {
            owner: "Owner".into(),
            name: "repo.rs".into(),
        })
    );
    for bad in [
        "repo",
        "/repo",
        "owner/",
        "a/b/c",
        "owner/..",
        "own er/repo",
        "o/r?x",
    ] {
        assert_eq!(RepoName::parse(bad), None, "{bad}");
    }
}
