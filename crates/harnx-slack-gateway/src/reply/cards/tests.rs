// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use harnx_core::tool::ToolCall;
use serde_json::json;

/// A record may count the details differently than this version. The row must still arrive, and
/// not be sent again and again.
#[test]
fn a_row_with_an_unusable_count_is_sent_whole_once() {
    let mut rows = Rows::default();
    let id = Some("a".to_owned());
    rows.call(&[ToolCall::new("bash_exec".into(), json!({}), id, None)]);
    rows.started("a", Some("é, ls"));
    for (details, reason) in [(1, "inside a character"), (100, "past the end")] {
        let mut shown = vec![ShownRow {
            id: "tool:1".into(),
            title: "another".into(),
            status: RowStatus::Running,
            details,
            has_link: false,
            earlier: false,
        }];
        let updates = changes(&rows, &shown);
        assert_eq!(updates[0].details.as_deref(), Some("é, ls"), "{reason}");
        accept(&mut shown, &updates, &rows);
        assert_eq!(changes(&rows, &shown), [], "{reason}");

        // What comes later is still told apart from what Slack has.
        let mut rows = rows.clone();
        let id = Some("b".to_owned());
        rows.call(&[ToolCall::new("bash_exec".into(), json!({}), id, None)]);
        rows.started("b", Some("pwd"));
        let updates = changes(&rows, &shown);
        assert_eq!(updates[0].details.as_deref(), Some("\npwd"), "{reason}");
    }
}
