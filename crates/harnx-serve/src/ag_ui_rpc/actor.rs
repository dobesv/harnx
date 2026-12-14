//! Resolve each mutating RPC once, after parameter and attachment checks.
//! Every operation of a multi-command request uses the same checked mailbox.

use super::{
    json_rpc_error, json_rpc_response, session_exists, AppResponse, RpcContext, SessionCommand,
    SessionHandle, SessionKey, INCARNATION_CHANGED, JSON_RPC_UNAVAILABLE_CODE,
    JSON_RPC_UNKNOWN_SESSION_CODE,
};
use crate::session_access::AuthorizedIncarnation;
use crate::session_actor::GuardedRequest;
use chrono::{DateTime, Utc};
use http::StatusCode;
use serde_json::{json, Value};

pub(super) struct ActorRequest<'a> {
    pub context: &'a RpcContext<'a>,
    pub key: &'a SessionKey,
}

pub(super) enum Operation {
    Prompt,
    Decision,
    Cancel,
    Compact,
}

pub(super) enum ActorError {
    Missing(Option<Value>),
    Unconfirmed,
    Storage(anyhow::Error),
}

impl ActorRequest<'_> {
    pub async fn resolve(&self, operation: Operation) -> Result<SessionHandle, ActorError> {
        let registry = self.context.registry;
        if let Some(authorized) = self.context.authorized_incarnation {
            let handle = registry.get_or_spawn(self.key.clone());
            return bind(handle, authorized).await;
        }
        // With rules disabled a prompt can create metadata. Cancel and
        // decisions also accept a promptless actor, compact needs a record.
        let needs_record = match operation {
            Operation::Prompt => false,
            Operation::Decision | Operation::Cancel => !registry.has_session(self.key),
            Operation::Compact => true,
        };
        if needs_record
            && !session_exists(self.context.config, self.key)
                .await
                .map_err(ActorError::Storage)?
        {
            let data = (!matches!(operation, Operation::Decision))
                .then(|| json!({"agent": self.key.agent(), "session": self.key.session}));
            return Err(ActorError::Missing(data));
        }
        Ok(registry.get_or_spawn(self.key.clone()))
    }

    pub async fn control<T: serde::Serialize>(
        self,
        id: Value,
        operation: Operation,
        submit: impl AsyncFn(&SessionHandle) -> Result<T, String>,
    ) -> anyhow::Result<AppResponse> {
        let handle = match self.resolve(operation).await {
            Ok(handle) => handle,
            Err(error) => return error.response(id),
        };
        match submit(&handle).await {
            Ok(outcome) => json_rpc_response(
                StatusCode::OK,
                json!({ "jsonrpc": "2.0", "id": id, "result": outcome }),
            ),
            Err(message) => json_rpc_response(
                StatusCode::SERVICE_UNAVAILABLE,
                json_rpc_error(id, JSON_RPC_UNAVAILABLE_CODE, &message, None),
            ),
        }
    }
}

async fn bind(
    handle: SessionHandle,
    authorized: DateTime<Utc>,
) -> Result<SessionHandle, ActorError> {
    let (reply, result) = tokio::sync::oneshot::channel();
    handle
        .tx
        .send(SessionCommand::Guarded {
            authorized,
            request: GuardedRequest::BindIncarnation(reply),
        })
        .await
        .map_err(|_| ActorError::Unconfirmed)?;
    match result.await {
        Ok(attached)
            if !handle.tx.is_closed()
                && AuthorizedIncarnation::admits(Some(authorized), attached) =>
        {
            Ok(handle)
        }
        _ => Err(ActorError::Unconfirmed),
    }
}

impl ActorError {
    pub fn response(self, id: Value) -> anyhow::Result<AppResponse> {
        match self {
            Self::Missing(data) => json_rpc_response(
                StatusCode::NOT_FOUND,
                json_rpc_error(id, JSON_RPC_UNKNOWN_SESSION_CODE, "session not found", data),
            ),
            Self::Unconfirmed => json_rpc_response(
                StatusCode::SERVICE_UNAVAILABLE,
                json_rpc_error(id, JSON_RPC_UNAVAILABLE_CODE, INCARNATION_CHANGED, None),
            ),
            Self::Storage(error) => Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::BodyExt;

    #[tokio::test]
    async fn guarded_rpc_requires_the_registered_actors_incarnation() {
        let expected = DateTime::UNIX_EPOCH;
        let other = expected + chrono::Duration::seconds(1);
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let handle = SessionHandle { tx, actor_id: 1 };
        let key = SessionKey::local("plain", "sample");
        let registry = super::super::SessionRegistry::default();
        registry.insert_handle_for_tests(key.clone(), handle.clone());
        let context = RpcContext {
            config: &Default::default(),
            registry: &registry,
            persistence: super::super::PersistenceKind::Nats,
            web_base_url: None,
            user_id: None,
            user_principals: None,
            attachment_access: None,
            authorized_incarnation: Some(expected),
        };
        let actor = ActorRequest {
            context: &context,
            key: &key,
        };
        for attached in [Some(expected), None, Some(other)] {
            let confirm = async {
                let Some(SessionCommand::Guarded {
                    authorized,
                    request: GuardedRequest::BindIncarnation(reply),
                }) = rx.recv().await
                else {
                    panic!("expected an incarnation check");
                };
                assert_eq!(authorized, expected);
                reply.send(attached).unwrap();
            };
            let (resolved, ()) = tokio::join!(actor.resolve(Operation::Prompt), confirm);
            match resolved {
                Ok(checked) => {
                    assert_eq!(attached, Some(expected));
                    assert!(checked.tx.same_channel(&handle.tx));
                }
                Err(error) => {
                    assert_ne!(attached, Some(expected));
                    let response = error.response(json!(7)).unwrap();
                    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
                    let bytes = response.into_body().collect().await.unwrap().to_bytes();
                    assert_eq!(
                        serde_json::from_slice::<Value>(&bytes).unwrap(),
                        json_rpc_error(json!(7), -32003, INCARNATION_CHANGED, None)
                    );
                }
            }
        }
    }
}
