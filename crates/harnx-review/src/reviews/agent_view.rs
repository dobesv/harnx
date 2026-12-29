// SPDX-License-Identifier: MIT OR Apache-2.0

//! What agents may see of a review. Prompts, `reviews_feedback`, `wait` and the agent write checks
//! all read it from here, never from the stored comments, which also hold unsubmitted text.

use super::model::{
    CommentAnchor, ReviewAuthor, ReviewComment, ReviewDoc, ReviewReply, ReviewerReady,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// The submitted part of a review.
#[derive(Clone, Debug)]
pub struct AgentView {
    /// In user id order.
    pub reviewers: Vec<ReviewerReady>,
    /// The threads `reviewers` selected, in the same order.
    pub threads: Vec<AgentThread>,
}

/// A submitted comment and its replies. Serialized field order is part of the feedback format:
/// agents join pages of its text by byte offset.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentThread {
    pub id: String,
    pub author: ReviewAuthor,
    pub content_version: u64,
    pub version: u64,
    pub body: String,
    pub anchor: CommentAnchor,
    pub replies: Vec<AgentReply>,
    pub completed: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentReply {
    pub id: String,
    pub author: ReviewAuthor,
    pub body: String,
    pub created_at: DateTime<Utc>,
}

/// Each reviewer whose whole ready selection resolves, with the threads it selects. Empty for a
/// review with a ledger, whose send state isn't read here yet.
pub fn agent_view(doc: &ReviewDoc) -> AgentView {
    let mut view = AgentView {
        reviewers: Vec::new(),
        threads: Vec::new(),
    };
    for ready in doc.reviewers.iter().flatten().map(|(_, ready)| ready) {
        // Validate the complete selection before exposing any of an author's ready feedback.
        if let Some(selected) = selected_comments(doc, ready) {
            view.threads.extend(selected.into_iter().map(agent_thread));
            view.reviewers.push(ready.clone());
        }
    }
    view
}

/// The comments of a ready selection, or `None` when any of them changed or is gone.
pub(super) fn selected_comments<'a>(
    doc: &'a ReviewDoc,
    ready: &ReviewerReady,
) -> Option<Vec<&'a ReviewComment>> {
    ready
        .selected
        .iter()
        .map(|item| {
            doc.comments.iter().find(|comment| {
                comment.id == item.id
                    && comment.content_version == item.content_version
                    && same_author(&comment.author, &ready.author)
            })
        })
        .collect()
}

// Names every field, here and in `agent_reply`, so that adding one to the stored types doesn't
// compile until someone decides whether agents may see it.
fn agent_thread(comment: &ReviewComment) -> AgentThread {
    let ReviewComment {
        id,
        author,
        content_version,
        version,
        body,
        anchor,
        replies,
        completed,
        created_at,
        updated_at,
        // Set only in reviews with a ledger, which `agent_view` leaves out.
        sent: _,
        reopened_by: _,
        reopened_in: _,
        completed_by: _,
        agent_version: _,
    } = comment.clone();
    AgentThread {
        id,
        author,
        content_version,
        version,
        body,
        anchor,
        replies: replies.into_iter().map(agent_reply).collect(),
        completed,
        created_at,
        updated_at,
    }
}

fn agent_reply(reply: ReviewReply) -> AgentReply {
    let ReviewReply {
        id,
        author,
        body,
        created_at,
        sent: _,
    } = reply;
    AgentReply {
        id,
        author,
        body,
        created_at,
    }
}

fn same_author(left: &ReviewAuthor, right: &ReviewAuthor) -> bool {
    match (left, right) {
        (
            ReviewAuthor::Github {
                github_user_id: left,
                ..
            },
            ReviewAuthor::Github {
                github_user_id: right,
                ..
            },
        ) => left == right,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reviews::model::test_support;
    use serde_json::{json, Value};

    fn author(user: u64) -> Value {
        json!({"kind": "github", "github_user_id": user, "login": format!("user{user}")})
    }

    fn comment(id: &str, user: u64, completed: bool) -> ReviewComment {
        serde_json::from_value(json!({
            "id": id, "author": author(user), "content_version": 2, "version": 5,
            "body": format!("body of {id}"),
            "anchor": {"plan": {"item_url": "cid:plan:a/b/c", "revision": 3}, "url": "http://h/#c"},
            "replies": [
                {"id": "r1", "author": {"kind": "machine", "principal": "agent"},
                 "body": "done", "created_at": "2026-12-11T01:00:00Z"},
                {"id": "r2", "author": author(user),
                 "body": "thanks", "created_at": "2026-12-11T02:00:00Z"},
            ],
            "completed": completed,
            "created_at": "2026-12-11T00:00:00Z", "updated_at": "2026-12-11T02:00:00Z",
        }))
        .unwrap()
    }

    fn select(doc: &mut ReviewDoc, user: u64, selected: &[(&str, u64)]) {
        let selected: Vec<_> = selected
            .iter()
            .map(|(id, version)| json!({"id": id, "content_version": version}))
            .collect();
        let ready = json!({"author": author(user), "selected": selected});
        doc.reviewers
            .get_or_insert_default()
            .insert(user, serde_json::from_value(ready).unwrap());
    }

    #[test]
    fn submitted_threads_serialize_as_their_stored_comments() {
        let mut doc = test_support::doc();
        doc.comments = vec![
            comment("open", 5, false),
            comment("draft", 5, false),
            comment("completed", 5, true),
        ];
        select(&mut doc, 5, &[("completed", 2), ("open", 2)]);
        select(&mut doc, 6, &[]);
        let view = agent_view(&doc);
        // As text, because feedback pages are byte ranges of it.
        assert_eq!(
            serde_json::to_string(&view.threads).unwrap(),
            serde_json::to_string(&[&doc.comments[2], &doc.comments[0]]).unwrap()
        );
        let approvals: Vec<_> = view
            .reviewers
            .iter()
            .map(|ready| ready.selected.is_empty())
            .collect();
        assert_eq!(approvals, [false, true]);
    }

    #[test]
    fn one_unresolved_selection_hides_all_of_that_reviewers_threads() {
        for unresolved in [("edited", 1), ("deleted", 2), ("someone-elses", 2)] {
            let mut doc = test_support::doc();
            doc.comments = vec![
                comment("mine", 5, false),
                comment("edited", 5, false),
                comment("someone-elses", 6, false),
            ];
            select(&mut doc, 5, &[("mine", 2), unresolved]);
            select(&mut doc, 6, &[("someone-elses", 2)]);
            let view = agent_view(&doc);
            assert_eq!(view.reviewers.len(), 1, "{unresolved:?}");
            assert_eq!(view.threads.len(), 1, "{unresolved:?}");
            assert_eq!(view.threads[0].id, "someone-elses");
        }
    }
}
