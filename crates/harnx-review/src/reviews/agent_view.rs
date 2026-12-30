// SPDX-License-Identifier: MIT OR Apache-2.0

//! What agents may see of a review. Prompts, `reviews_feedback`, `wait` and the agent write checks
//! all read it from here, never from the stored comments, which also hold unsubmitted text.

use super::{
    ledger::last_sent,
    model::{CommentAnchor, ReviewAuthor, ReviewComment, ReviewDoc, ReviewReply, ReviewerReady},
};
use crate::model::Repository;
use chrono::{DateTime, Utc};
use history::AgentHistory;
use serde::{Deserialize, Serialize};

pub(super) mod history;

/// The submitted part of a review.
#[derive(Clone, Debug)]
pub struct AgentView {
    /// In user id order. Empty for a review with a ledger, which has `history` instead.
    pub reviewers: Vec<ReviewerReady>,
    /// The threads `reviewers` selected, in the same order. With a ledger, every thread in which
    /// a reviewer submitted something, in the order of `ReviewDoc::comments`.
    pub threads: Vec<AgentThread>,
    /// Who submitted what. `None` for a review without a ledger.
    pub(super) history: Option<AgentHistory>,
}

impl AgentView {
    /// Whether a reviewer submitted anything, which can be only a verdict or a message.
    pub(crate) fn has_feedback(&self) -> bool {
        let history = self.history.as_ref();
        self.has_prompt_feedback() || history.is_some_and(|history| !history.submissions.is_empty())
    }

    /// Whether the prompt text has something to say. It doesn't know submissions yet, and calls a
    /// review without comments an approval, so it mustn't be sent for only a verdict or a message.
    pub(crate) fn has_prompt_feedback(&self) -> bool {
        !self.threads.is_empty() || !self.reviewers.is_empty()
    }
}

/// A submitted comment and its replies. Serialized field order is part of the feedback format:
/// agents join pages of its text by byte offset.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentThread {
    pub id: String,
    pub author: ReviewAuthor,
    /// `None` for a review with a ledger: it counts unsent edits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_version: Option<u64>,
    /// What replying and resolving check. Unsent changes leave it as it is.
    pub version: u64,
    /// As last submitted. `None` while the original comment is still a draft in a thread where
    /// someone else submitted a reply.
    pub body: Option<String>,
    pub anchor: CommentAnchor,
    pub replies: Vec<AgentReply>,
    pub completed: bool,
    pub created_at: DateTime<Utc>,
    /// `None` for a review with a ledger: unsent changes set it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<DateTime<Utc>>,
    /// `None` for a review without a ledger.
    #[serde(flatten)]
    pub send_state: Option<AgentSendState>,
}

/// Which submissions sent a thread. All fields are always present, so that a missing one can't be
/// taken for a review without a ledger.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentSendState {
    /// `None` when `body` is.
    pub body_sent: Option<SubmissionSpan>,
    /// The submission that last reopened the thread.
    pub reopened_in: Option<u64>,
    /// See `ReviewComment::unsubmitted_by`.
    pub unsubmitted_by: Vec<String>,
}

/// The submissions that first sent a comment and that sent its latest wording.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct SubmissionSpan {
    pub first: u64,
    pub last: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentReply {
    pub id: String,
    pub author: ReviewAuthor,
    pub body: String,
    pub created_at: DateTime<Utc>,
    /// The submission that sent it. `None` for agents' replies, and in reviews without a ledger.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submission: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SubmittedReview {
    pub repo: Repository,
    pub head_sha: String,
    pub review_exists: bool,
    pub ready: bool,
    pub reviewers: Vec<ReviewerReady>,
    pub comments: Vec<AgentThread>,
    pub url: String,
    pub generation: Option<String>,
}

/// Each reviewer whose whole ready selection resolves, with the threads it selects. For a review
/// with a ledger, what was submitted in each thread.
pub fn agent_view(doc: &ReviewDoc) -> AgentView {
    let threads: Vec<_> = sent_comments(doc).map(sent_thread).collect();
    let ledger = doc.ledger.as_ref();
    let mut view = AgentView {
        reviewers: Vec::new(),
        history: ledger.map(|ledger| AgentHistory::new(ledger, &threads)),
        threads,
    };
    for (ready, selected) in ready_selections(doc) {
        view.threads.extend(selected.into_iter().map(ready_thread));
        view.reviewers.push(ready.clone());
    }
    view
}

/// Whether [`agent_view`] shows the thread.
pub(super) fn agents_can_see(doc: &ReviewDoc, id: &str) -> bool {
    let selected = ready_selections(doc).flat_map(|(_, selected)| selected);
    sent_comments(doc)
        .chain(selected)
        .any(|comment| comment.id == id)
}

/// The comments of a review with a ledger that hold something a reviewer submitted. None for
/// other reviews, whose comments have no send state.
fn sent_comments(doc: &ReviewDoc) -> impl Iterator<Item = &ReviewComment> {
    let has_ledger = doc.ledger.is_some();
    let comments = doc.comments.iter();
    comments.filter(move |comment| has_ledger && last_sent(comment).is_some())
}

/// The reviewers whose selection is complete. One that isn't shows nothing of that reviewer's.
fn ready_selections(
    doc: &ReviewDoc,
) -> impl Iterator<Item = (&ReviewerReady, Vec<&ReviewComment>)> {
    let reviewers = doc
        .reviewers
        .iter()
        .flat_map(|reviewers| reviewers.values());
    reviewers.filter_map(|ready| Some((ready, selected_comments(doc, ready)?)))
}

/// The comments of a ready selection, or `None` when any of them changed or is gone.
pub(super) fn selected_comments<'a>(
    doc: &'a ReviewDoc,
    ready: &ReviewerReady,
) -> Option<Vec<&'a ReviewComment>> {
    let reviewer = ready.author.reviewer_id()?;
    ready
        .selected
        .iter()
        .map(|item| {
            doc.comments.iter().find(|comment| {
                comment.id == item.id
                    && comment.content_version == item.content_version
                    && comment.author.owns(reviewer)
            })
        })
        .collect()
}

// Names every field, here and in the two functions below, so that adding one to the stored types
// doesn't compile until someone decides whether agents may see it.
fn ready_thread(comment: &ReviewComment) -> AgentThread {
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
        // Set only in reviews with a ledger.
        sent: _,
        reopened_by: _,
        reopened_in: _,
        completed_by: _,
        agent_version: _,
        unsubmitted_by: _,
    } = comment.clone();
    AgentThread {
        id,
        author,
        content_version: Some(content_version),
        version,
        body: Some(body),
        anchor,
        replies: replies.into_iter().map(agent_reply).collect(),
        completed,
        created_at,
        updated_at: Some(updated_at),
        send_state: None,
    }
}

/// What agents may see of a comment in a review with a ledger.
fn sent_thread(comment: &ReviewComment) -> AgentThread {
    let ReviewComment {
        id,
        author,
        anchor,
        replies,
        // A pending reopening isn't sent, so this is what agents see even while there is one.
        completed,
        created_at,
        sent,
        reopened_in,
        unsubmitted_by,
        // Read through the functions below, which know what was sent.
        version: _,
        agent_version: _,
        body: _,
        // Say that something unsent changed.
        reopened_by: _,
        content_version: _,
        updated_at: _,
        completed_by: _,
    } = comment.clone();
    let replies = replies.into_iter().filter(agents_see_reply);
    AgentThread {
        id,
        author,
        content_version: None,
        version: version_for_agents(comment),
        body: sent_text(comment).map(str::to_owned),
        anchor,
        replies: replies.map(agent_reply).collect(),
        completed,
        created_at,
        updated_at: None,
        send_state: Some(AgentSendState {
            body_sent: sent.map(|sent| SubmissionSpan {
                first: sent.first,
                last: sent.last,
            }),
            reopened_in,
            unsubmitted_by,
        }),
    }
}

/// The version agents are given and send back. The same as `version` in reviews without a ledger.
pub(crate) fn version_for_agents(comment: &ReviewComment) -> u64 {
    comment.agent_version.unwrap_or(comment.version)
}

/// The original comment as agents last read it, or `None` if it was never sent.
pub(super) fn sent_text(comment: &ReviewComment) -> Option<&str> {
    let sent = comment.sent.as_ref()?;
    Some(sent.body.as_deref().unwrap_or(&comment.body))
}

/// The replies agents see in a comment of a review with a ledger.
pub(super) fn visible_replies(comment: &ReviewComment) -> impl Iterator<Item = &ReviewReply> {
    comment
        .replies
        .iter()
        .filter(|reply| agents_see_reply(reply))
}

/// Agents' own replies need no sending.
fn agents_see_reply(reply: &ReviewReply) -> bool {
    reply.sent.is_some() || reply.author.reviewer_id().is_none()
}

fn agent_reply(reply: ReviewReply) -> AgentReply {
    let ReviewReply {
        id,
        author,
        body,
        created_at,
        sent: submission,
    } = reply;
    AgentReply {
        id,
        author,
        body,
        created_at,
        submission,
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

    /// Agents may not answer a thread that they can't read, even if it's fine by itself.
    #[test]
    fn agents_can_answer_only_threads_of_complete_selections() {
        let mut doc = test_support::doc();
        doc.comments = vec![comment("mine", 5, false), comment("edited", 5, false)];
        select(&mut doc, 5, &[("mine", 2), ("edited", 2)]);
        assert!(agents_can_see(&doc, "mine") && agent_view(&doc).has_feedback());
        select(&mut doc, 5, &[("mine", 2), ("edited", 1)]);
        assert!(!agents_can_see(&doc, "mine") && !agent_view(&doc).has_feedback());
    }

    /// GitHub logins can change; the user id can't.
    #[test]
    fn a_renamed_reviewers_selection_still_resolves() {
        let mut doc = test_support::doc();
        doc.comments = vec![comment("mine", 5, false)];
        select(&mut doc, 5, &[("mine", 2)]);
        let ready = doc.reviewers.as_mut().unwrap().get_mut(&5).unwrap();
        ready.author = ReviewAuthor::Github {
            github_user_id: 5,
            login: "renamed".into(),
        };
        assert_eq!(agent_view(&doc).threads.len(), 1);
    }
}
