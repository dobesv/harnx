// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{
    agent_view::{agents_can_see, version_for_agents, visible_replies},
    conflict,
    idempotency::Idempotency,
    ledger::{changes, CompletedBy},
    model::{
        AddReply, ReviewAuthor, ReviewComment, ReviewDoc, ReviewReply, ReviewVersion, SetCompleted,
    },
    mutation::Written,
    random_id, validation, ReviewStore,
};
use crate::{
    auth::BrowserActor,
    error::{Error, Result},
    model::ReviewTarget,
};
use axum::http::StatusCode;
use chrono::Utc;

/// One reply request: the thread, its content and optional idempotency key.
struct ReplyWrite<'a> {
    id: &'a str,
    request: &'a AddReply,
    idempotency: Option<&'a Idempotency>,
}

impl ReviewStore {
    pub async fn reply(
        &self,
        target: &ReviewTarget,
        actor: &ReviewAuthor,
        id: &str,
        request: &AddReply,
        idempotency: Option<&Idempotency>,
    ) -> Result<Written> {
        let write = ReplyWrite {
            id,
            request,
            idempotency,
        };
        self.reply_inner(target, actor, write, false).await
    }
    pub async fn reply_submitted(
        &self,
        target: &ReviewTarget,
        actor: &ReviewAuthor,
        id: &str,
        request: &AddReply,
        idempotency: Option<&Idempotency>,
    ) -> Result<ReviewVersion> {
        validation::machine_target(target)?;
        let write = ReplyWrite {
            id,
            request,
            idempotency,
        };
        let written = self.reply_inner(target, actor, write, true).await?;
        Ok(written.version)
    }
    async fn reply_inner(
        &self,
        target: &ReviewTarget,
        actor: &ReviewAuthor,
        write: ReplyWrite<'_>,
        submitted_only: bool,
    ) -> Result<Written> {
        let ReplyWrite {
            id,
            request,
            idempotency,
        } = write;
        validation::body_text(&request.body)?;
        let reply = ReviewReply {
            id: random_id()?,
            author: actor.clone(),
            body: request.body.clone(),
            created_at: Utc::now(),
            sent: None,
        };
        let update = self.mutate_changed(target, &request.generation, |doc, _| {
            if let Some(idempotency) = idempotency {
                // Before the version and submitted checks: the reply already committed, so a
                // retry reports that success even after a refetch bumped the version or the
                // author unsubmitted the comment, instead of conflicting or posting again.
                if idempotency.seen(doc)? {
                    return Ok(false);
                }
            }
            check_submitted(doc, id, submitted_only)?;
            let has_ledger = doc.ledger.is_some();
            let unsent = has_ledger && actor.reviewer_id().is_some();
            let comment = thread_comment(doc, id, submitted_only, request.version)?;
            let counted = if submitted_only && has_ledger {
                // An agent must not be refused for replies it can't see. People can't add to a
                // full thread, so at most 100 are unsent and a thread never holds more than 200.
                visible_replies(comment).count()
            } else {
                comment.replies.len()
            };
            if counted >= validation::REPLIES {
                return Err(Error::limit("comment already has 100 or more replies"));
            }
            comment.replies.push(reply.clone());
            if unsent {
                changes::mark_unsent_change(comment);
            } else {
                changes::mark_visible_change(comment);
            }
            if let Some(idempotency) = idempotency {
                idempotency.record(doc, &reply.id);
            }
            Ok(true)
        });
        let (version, changed) = update.await?;
        let written = Written {
            version,
            id: Some(reply.id),
            replayed: false,
        };
        Ok(written.or_replay(changed, idempotency))
    }
    pub async fn complete(
        &self,
        target: &ReviewTarget,
        actor: &BrowserActor,
        id: &str,
        request: &SetCompleted,
    ) -> Result<ReviewVersion> {
        let by = CompletedBy::Human(actor.into());
        self.complete_inner(target, id, request, by).await
    }
    pub async fn complete_submitted(
        &self,
        target: &ReviewTarget,
        id: &str,
        request: &SetCompleted,
    ) -> Result<ReviewVersion> {
        validation::machine_target(target)?;
        self.complete_inner(target, id, request, CompletedBy::Agent)
            .await
    }
    async fn complete_inner(
        &self,
        target: &ReviewTarget,
        id: &str,
        request: &SetCompleted,
        by: CompletedBy,
    ) -> Result<ReviewVersion> {
        let submitted_only = by == CompletedBy::Agent;
        self.mutate(target, &request.generation, |doc, _| {
            check_submitted(doc, id, submitted_only)?;
            let has_ledger = doc.ledger.is_some();
            let comment = thread_comment(doc, id, submitted_only, request.version)?;
            if has_ledger {
                return Ok(changes::set_completed(comment, &by, request.completed));
            }
            if comment.completed == request.completed {
                return Ok(false);
            }
            comment.completed = request.completed;
            changes::mark_visible_change(comment);
            Ok(true)
        })
        .await
    }
}

fn thread_comment<'a>(
    doc: &'a mut ReviewDoc,
    id: &str,
    from_agent: bool,
    version: u64,
) -> Result<&'a mut ReviewComment> {
    let mut comments = doc.comments.iter_mut();
    let comment = comments
        .find(|comment| comment.id == id)
        .ok_or_else(conflict)?;
    let current = if from_agent {
        version_for_agents(comment)
    } else {
        comment.version
    };
    if current != version {
        return Err(conflict());
    }
    Ok(comment)
}

fn check_submitted(doc: &ReviewDoc, id: &str, required: bool) -> Result<()> {
    if !required || agents_can_see(doc, id) {
        return Ok(());
    }
    Err(deleted_by_reviewer(doc, id).unwrap_or(Error::new(
        StatusCode::NOT_FOUND,
        "comment_not_submitted",
        "comment is not currently submitted; refetch submitted review",
    )))
}

/// The error for an agent that names a thread it could see until a reviewer deleted it.
pub(super) fn deleted_by_reviewer(doc: &ReviewDoc, id: &str) -> Option<Error> {
    let mut deleted = doc.ledger.iter().flat_map(|ledger| &ledger.deleted);
    deleted.any(|thread| thread.id == id).then_some(Error::new(
        StatusCode::NOT_FOUND,
        "comment_deleted",
        "the reviewer deleted this comment and its replies; nothing is left to answer",
    ))
}
