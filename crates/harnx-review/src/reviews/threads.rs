// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{
    conflict,
    idempotency::Idempotency,
    model::{
        AddReply, ReviewAuthor, ReviewComment, ReviewDoc, ReviewReply, ReviewVersion, SetCompleted,
    },
    random_id, validation, ReviewStore,
};
use crate::{
    error::{Error, Result},
    model::ReviewTarget,
};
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
    ) -> Result<ReviewVersion> {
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
        self.reply_inner(target, actor, write, true).await
    }
    async fn reply_inner(
        &self,
        target: &ReviewTarget,
        actor: &ReviewAuthor,
        write: ReplyWrite<'_>,
        submitted_only: bool,
    ) -> Result<ReviewVersion> {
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
        };
        self.mutate(target, &request.generation, |doc, _| {
            if let Some(idempotency) = idempotency {
                // Before the version and submitted checks: the reply already committed, so a
                // retry reports that success even after a refetch bumped the version or the
                // author unsubmitted the comment, instead of conflicting or posting again.
                if idempotency.seen(doc)? {
                    return Ok(false);
                }
            }
            check_submitted(doc, id, submitted_only)?;
            let comment = thread_comment(doc, id, request.version)?;
            if comment.replies.len() >= validation::REPLIES {
                return Err(Error::limit("comment has 100 replies"));
            }
            comment.replies.push(reply.clone());
            comment.version += 1;
            comment.updated_at = Utc::now();
            if let Some(idempotency) = idempotency {
                idempotency.record(doc, &reply.id);
            }
            Ok(true)
        })
        .await
    }
    pub async fn complete(
        &self,
        target: &ReviewTarget,
        id: &str,
        request: &SetCompleted,
    ) -> Result<ReviewVersion> {
        self.complete_inner(target, id, request, false).await
    }
    pub async fn complete_submitted(
        &self,
        target: &ReviewTarget,
        id: &str,
        request: &SetCompleted,
    ) -> Result<ReviewVersion> {
        validation::machine_target(target)?;
        self.complete_inner(target, id, request, true).await
    }
    async fn complete_inner(
        &self,
        target: &ReviewTarget,
        id: &str,
        request: &SetCompleted,
        submitted_only: bool,
    ) -> Result<ReviewVersion> {
        self.mutate(target, &request.generation, |doc, _| {
            check_submitted(doc, id, submitted_only)?;
            let comment = thread_comment(doc, id, request.version)?;
            if comment.completed == request.completed {
                return Ok(false);
            }
            comment.completed = request.completed;
            comment.version += 1;
            comment.updated_at = Utc::now();
            Ok(true)
        })
        .await
    }
}
fn thread_comment<'a>(
    doc: &'a mut ReviewDoc,
    id: &str,
    version: u64,
) -> Result<&'a mut ReviewComment> {
    let comment = doc
        .comments
        .iter_mut()
        .find(|comment| comment.id == id)
        .ok_or_else(conflict)?;
    if comment.version != version {
        return Err(conflict());
    }
    Ok(comment)
}
fn check_submitted(doc: &ReviewDoc, id: &str, required: bool) -> Result<()> {
    if required
        && !doc.reviewers.iter().any(|(user, ready)| {
            ready.selected.iter().any(|item| {
                item.id == id
                    && doc.comments.iter().any(|c| {
                        c.id == id
                            && c.content_version == item.content_version
                            && c.author.owns(*user)
                    })
            })
        })
    {
        return Err(Error::new(
            axum::http::StatusCode::NOT_FOUND,
            "comment_not_submitted",
            "comment is not currently submitted; refetch submitted review",
        ));
    }
    Ok(())
}
