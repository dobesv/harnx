// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{
    conflict,
    idempotency::Idempotency,
    ledger::{changes, deleted_thread},
    model::{
        AnchorLocation, CommentAnchor, DeleteComment, EditComment, ReviewComment, ReviewDoc,
        ReviewVersion, ReviewerReady, SubmitReview,
    },
    random_id, validation, ReviewStore,
};
use crate::{
    auth::BrowserActor,
    delivery::News,
    error::{Error, Result},
    model::ReviewTarget,
};
use chrono::Utc;
use std::collections::BTreeMap;

type ReadySelections = BTreeMap<u64, ReviewerReady>;

/// A comment to add to the review at `generation`.
pub(crate) struct NewComment<'a> {
    pub generation: &'a str,
    pub body: &'a str,
    pub anchor: CommentAnchor,
    /// Dedupes a retried create; `None` creates a comment on every call.
    pub idempotency: Option<&'a Idempotency>,
}

/// The review after a comment or reply was added to it, and which one that was.
#[derive(Clone, Debug)]
pub struct Written {
    pub version: ReviewVersion,
    /// `None` only for a replay of a write recorded before records kept the id.
    pub id: Option<String>,
    /// An earlier request with the same idempotency key had already added it.
    pub replayed: bool,
}
impl Written {
    /// `self`, unless the update changed nothing because it found the key of `idempotency`.
    pub(super) fn or_replay(self, changed: bool, idempotency: Option<&Idempotency>) -> Self {
        match idempotency {
            Some(idempotency) if !changed => idempotency.replay(self.version),
            _ => self,
        }
    }
}
impl Idempotency {
    /// The answer to a request whose key `version` already holds.
    pub(super) fn replay(&self, version: ReviewVersion) -> Written {
        Written {
            id: self.created(&version.review),
            version,
            replayed: true,
        }
    }
}

impl ReviewStore {
    /// Adds the comment, or finds the one an earlier call with the same idempotency key added.
    pub(crate) async fn create_comment(
        &self,
        target: &ReviewTarget,
        actor: &BrowserActor,
        new: NewComment<'_>,
    ) -> Result<Written> {
        let NewComment {
            generation,
            body,
            anchor,
            idempotency,
        } = new;
        validation::body_text(body)?;
        match (&anchor.location, target) {
            (AnchorLocation::Git(git), _) if git.snapshot.review_target() == *target => (),
            (AnchorLocation::Plan { plan }, ReviewTarget::Plan { plan_url }) => {
                validation::plan_anchor(&validation::plan_target_url(plan_url)?, plan)?;
            }
            _ => return Err(Error::invalid("anchor belongs to another review target")),
        }
        let comment = unsent_comment(actor, body, anchor)?;
        let (version, changed) = self
            .mutate_changed(target, generation, |doc, _| {
                if let Some(idempotency) = idempotency {
                    if idempotency.seen(doc)? {
                        // Already created: answer with the current document, which holds it.
                        return Ok(false);
                    }
                }
                if doc.comments.len() >= validation::COMMENTS {
                    return Err(Error::limit(
                        "review has 300 comments; remove feedback before adding more",
                    ));
                }
                if let Some(idempotency) = idempotency {
                    idempotency.record(doc, &comment.id);
                }
                doc.comments.push(comment.clone());
                // With a ledger, a new comment leaves what was already submitted alone.
                if let Some(reviewers) = &mut doc.reviewers {
                    reviewers.remove(&actor.github_user_id);
                }
                Ok(true)
            })
            .await?;
        let written = Written {
            version,
            id: Some(comment.id),
            replayed: false,
        };
        Ok(written.or_replay(changed, idempotency))
    }
    pub async fn edit_comment(
        &self,
        target: &ReviewTarget,
        actor: &BrowserActor,
        id: &str,
        request: &EditComment,
    ) -> Result<ReviewVersion> {
        validation::body_text(&request.body)?;
        self.mutate(target, &request.generation, |doc, _| {
            let has_ledger = doc.ledger.is_some();
            let comment = own_comment(doc, id, actor.github_user_id, request.content_version)?;
            if comment.body == request.body {
                return Ok(false);
            }
            if has_ledger {
                changes::edit_text(comment, &request.body);
            } else {
                comment.body.clone_from(&request.body);
                comment.content_version += 1;
                changes::mark_visible_change(comment);
            }
            withdraw_selection(doc, actor.github_user_id, id);
            Ok(true)
        })
        .await
    }
    pub async fn delete_comment(
        &self,
        target: &ReviewTarget,
        actor: &BrowserActor,
        id: &str,
        request: &DeleteComment,
    ) -> Result<ReviewVersion> {
        self.mutate(target, &request.generation, |doc, _| {
            let comment = own_comment(doc, id, actor.github_user_id, request.content_version)?;
            let deleted = deleted_thread(comment);
            if let Some(ledger) = &mut doc.ledger {
                ledger.deleted.extend(deleted);
            }
            doc.comments.retain(|comment| comment.id != id);
            withdraw_selection(doc, actor.github_user_id, id);
            Ok(true)
        })
        .await
    }
    /// Turns on submit delivery. Only the first call takes effect.
    pub(crate) fn enable_delivery(&self, delivery: std::sync::Arc<crate::delivery::Delivery>) {
        let _ = self.delivery.set(delivery);
    }
    pub(super) fn deliver_submitted(&self, committed: &ReviewVersion, news: News) {
        if let Some(delivery) = self.delivery.get() {
            crate::delivery::spawn(delivery, committed.clone(), news);
        }
    }
    /// Records the actor's ready selection. When it changed on a pushed review, the linked
    /// sessions are prompted in the background; that never fails the submit.
    pub async fn submit(
        &self,
        target: &ReviewTarget,
        actor: &BrowserActor,
        request: &SubmitReview,
    ) -> Result<ReviewVersion> {
        let mut selected = request.selected.clone();
        selected.sort_by(|a, b| a.id.cmp(&b.id));
        if selected.len() > validation::COMMENTS
            || selected.windows(2).any(|w| w[0].id == w[1].id)
            || request.expected_revision == 0
        {
            return Err(Error::invalid(
                "invalid Submit selection or expected revision",
            ));
        }
        let (committed, changed) = self
            .mutate_changed(target, &request.generation, |doc, revision| {
                require_reviewers(doc)?;
                for item in &selected {
                    own_comment(doc, &item.id, actor.github_user_id, item.content_version)?;
                }
                let reviewers = require_reviewers(doc)?;
                if reviewers
                    .get(&actor.github_user_id)
                    .is_some_and(|ready| ready.selected == selected)
                {
                    return Ok(false);
                }
                if revision != request.expected_revision {
                    return Err(conflict());
                }
                if !reviewers.contains_key(&actor.github_user_id)
                    && reviewers.len() >= validation::REVIEWERS
                {
                    return Err(Error::limit("review has 300 ready reviewers"));
                }
                reviewers.insert(
                    actor.github_user_id,
                    ReviewerReady {
                        author: actor.into(),
                        selected: selected.clone(),
                    },
                );
                doc.submits += 1;
                Ok(true)
            })
            .await?;
        if changed {
            self.deliver_submitted(&committed, News::Selections);
        }
        Ok(committed)
    }
}
fn unsent_comment(
    actor: &BrowserActor,
    body: &str,
    anchor: CommentAnchor,
) -> Result<ReviewComment> {
    let now = Utc::now();
    Ok(ReviewComment {
        id: random_id()?,
        author: actor.into(),
        content_version: 1,
        version: 1,
        body: body.into(),
        anchor,
        replies: Vec::new(),
        completed: false,
        created_at: now,
        updated_at: now,
        sent: None,
        reopened_by: None,
        reopened_in: None,
        completed_by: None,
        agent_version: None,
        unsubmitted_by: Vec::new(),
    })
}
fn own_comment<'a>(
    doc: &'a mut ReviewDoc,
    id: &str,
    user: u64,
    content_version: u64,
) -> Result<&'a mut ReviewComment> {
    let comment = doc
        .comments
        .iter_mut()
        .find(|comment| comment.id == id)
        .ok_or_else(conflict)?;
    if !comment.author.owns(user) {
        return Err(Error::forbidden());
    }
    if comment.content_version != content_version {
        return Err(conflict());
    }
    Ok(comment)
}

/// The ready selections, for the submit that chooses them. A review with a ledger has none and is
/// submitted another way, so that submit is refused.
fn require_reviewers(doc: &mut ReviewDoc) -> Result<&mut ReadySelections> {
    doc.reviewers.as_mut().ok_or(Error::new(
        axum::http::StatusCode::BAD_REQUEST,
        "page_outdated",
        "this review uses a newer format; reload the page",
    ))
}

/// Only for reviews without a ledger; in others, what was submitted stays submitted.
fn withdraw_selection(doc: &mut ReviewDoc, user: u64, id: &str) {
    let Some(reviewers) = &mut doc.reviewers else {
        return;
    };
    if reviewers.get(&user).is_some_and(|ready| {
        ready.selected.is_empty() || ready.selected.iter().any(|item| item.id == id)
    }) {
        // Readiness is the author's exact selection, not the surviving subset of it.
        reviewers.remove(&user);
    }
}
