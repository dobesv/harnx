//! Request/reply calls from AG-UI routes into a session actor's mailbox.
//!
//! A closed mailbox or dropped reply means the actor stopped or retired; the
//! route answers 503 instead of panicking.

use super::{AgUiError, UnsubscribeOnDrop};
use crate::ag_ui_rpc::{DecisionError, INCARNATION_CHANGED};
use crate::interrupt_resume::InterruptResume;
use crate::local_observer::LocalObserver;
use crate::session_access::AuthorizedIncarnation;
use crate::session_actor::{
    PromptResult, SessionCommand, SessionHandle, SessionKey, SessionPromptOptions, SessionRegistry,
    SubscribeResult,
};
use chrono::{DateTime, Utc};

pub(super) async fn subscribe(
    handle: &SessionHandle,
    authorized: Option<DateTime<Utc>>,
) -> Result<SubscribeResult, AgUiError> {
    let (reply, reply_rx) = tokio::sync::oneshot::channel();
    let command = match authorized {
        Some(authorized) => SessionCommand::Guarded {
            authorized,
            request: crate::session_actor::GuardedRequest::Subscribe(reply),
        },
        None => SessionCommand::Subscribe { reply },
    };
    handle
        .tx
        .send(command)
        .await
        .map_err(|_| actor_unavailable())?;
    reply_rx.await.map_err(|_| match authorized {
        Some(_) => AgUiError::Unavailable(INCARNATION_CHANGED.to_string()),
        None => actor_unavailable(),
    })
}

/// Subscribe to the actor serving the session's current incarnation.
///
/// An actor that finds its session deleted and recreated answers once with an
/// identity error, closes its mailbox and deregisters. Attach once more through
/// the registry, which hands out the new incarnation's actor. Either way the
/// attached incarnation must be the one the access guard authorized: a
/// session recreated after the guard may belong to someone else.
pub(crate) async fn subscribe_current(
    registry: &SessionRegistry,
    key: &SessionKey,
    authorized: Option<DateTime<Utc>>,
) -> Result<(SessionHandle, SubscribeResult), AgUiError> {
    let handle = registry.get_or_spawn(key.clone());
    let subscription = subscribe(&handle, authorized).await;
    let (handle, subscription) = if handle.tx.is_closed() {
        let handle = registry.get_or_spawn(key.clone());
        let subscription = subscribe(&handle, authorized).await?;
        (handle, subscription)
    } else {
        (handle, subscription?)
    };
    let attached = subscription
        .observer
        .as_deref()
        .map(LocalObserver::incarnation);
    if AuthorizedIncarnation::admits(authorized, attached) {
        return Ok((handle, subscription));
    }
    drop(UnsubscribeOnDrop { handle });
    Err(AgUiError::Unavailable(INCARNATION_CHANGED.to_string()))
}

pub(super) async fn prompt(
    handle: &SessionHandle,
    text: &str,
    options: SessionPromptOptions,
) -> Result<PromptResult, AgUiError> {
    let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
    handle
        .tx
        .send(SessionCommand::Prompt {
            text: text.to_string(),
            options,
            reply: reply_tx,
        })
        .await
        .map_err(|_| actor_unavailable())?;
    reply_rx.await.map_err(|_| actor_unavailable())
}

pub(super) fn actor_unavailable() -> AgUiError {
    AgUiError::Unavailable("session actor unavailable; retry the request".to_string())
}

/// Attach to the session's current actor, then route any resume decisions
/// to it. Attaching first means decisions only reach the incarnation the
/// guard authorized, never a session recreated since for another owner.
pub(super) async fn attach_for_run(
    registry: &SessionRegistry,
    key: &SessionKey,
    authorized: Option<DateTime<Utc>>,
    resume: Vec<InterruptResume>,
) -> Result<(SessionHandle, SubscribeResult, UnsubscribeOnDrop), AgUiError> {
    let (handle, subscription) = subscribe_current(registry, key, authorized).await?;
    let unsubscribe_guard = UnsubscribeOnDrop {
        handle: handle.clone(),
    };
    if resume.is_empty() {
        return Ok((handle, subscription, unsubscribe_guard));
    }
    route_resume_decisions(&handle, resume).await?;
    // The stream starts from the state after the decisions, as before:
    // resubscribe on the same actor, then release the first subscription.
    let subscription = subscribe(&handle, authorized).await?;
    // An actor that retired after taking the decisions answers with an
    // identity error and closes its mailbox; the client can retry.
    if handle.tx.is_closed() {
        return Err(actor_unavailable());
    }
    drop(unsubscribe_guard);
    let unsubscribe_guard = UnsubscribeOnDrop {
        handle: handle.clone(),
    };
    Ok((handle, subscription, unsubscribe_guard))
}

async fn route_resume_decisions(
    handle: &SessionHandle,
    decisions: Vec<InterruptResume>,
) -> Result<(), AgUiError> {
    for decision in decisions {
        crate::ag_ui_rpc::route_hitl_decision(
            handle,
            decision.interrupt_id,
            matches!(
                decision.status,
                crate::interrupt_resume::InterruptResumeStatus::Approved
            ),
            decision.payload.reason,
        )
        .await
        .map_err(|error| match error {
            DecisionError::Failed(reason) if !handle.tx.is_closed() => AgUiError::Internal(reason),
            DecisionError::Failed(_) | DecisionError::NoReply => actor_unavailable(),
        })?;
    }
    Ok(())
}
