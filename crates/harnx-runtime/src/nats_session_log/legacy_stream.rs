//! Opening a legacy session's own `SESSION_<hash>` stream.

use super::by_layout::off_stack;
use super::{NatsSessionLog, DUPLICATE_WINDOW};
use crate::nats_admin::stream_missing;
use anyhow::{Context as _, Result};
use async_nats::jetstream::{
    context::{
        CreateStreamError, CreateStreamErrorKind, GetStreamError, GetStreamErrorKind, RequestError,
        RequestErrorKind,
    },
    stream::{Config as StreamConfig, RetentionPolicy, Stream},
};
use std::error::Error as _;

impl NatsSessionLog {
    /// Open the stream, creating it when missing if this handle has a
    /// creation replica count.
    pub(super) async fn ensure_stream(&self) -> Result<Stream> {
        let Some(replicas) = self.creation_replicas else {
            return self
                .jetstream
                .get_stream(&self.stream_name)
                .await
                .with_context(|| self.open_failure());
        };

        self.jetstream
            .get_or_create_stream(StreamConfig {
                name: self.stream_name.clone(),
                subjects: vec![self.subject.clone()],
                retention: RetentionPolicy::Limits,
                duplicate_window: DUPLICATE_WINDOW,
                num_replicas: replicas,
                ..Default::default()
            })
            .await
            .with_context(|| self.create_failure(replicas))
    }

    /// [`Self::ensure_stream`]'s first request and nothing more: the stream,
    /// `None` when it is missing, or the error `ensure_stream` returns for a
    /// failed lookup, typed and worded the same.
    pub(super) async fn find_stream(&self) -> Result<Option<Stream>> {
        Ok(self.look_up_stream().await?.ok())
    }

    /// [`Self::find_stream`], keeping the lookup's stream-not-found error
    /// for a missing stream, so a caller that reports it as an error keeps
    /// it typed.
    pub(super) async fn look_up_stream(&self) -> Result<Result<Stream, Box<GetStreamError>>> {
        match self.jetstream.get_stream(&self.stream_name).await {
            Ok(stream) => Ok(Ok(stream)),
            Err(error) if stream_missing(&error.kind()) => Ok(Err(Box::new(error))),
            Err(error) => Err(match self.creation_replicas {
                None => anyhow::Error::new(error).context(self.open_failure()),
                Some(replicas) => anyhow::Error::new(as_create_error(error))
                    .context(self.create_failure(replicas)),
            }),
        }
    }

    /// Whether the session's own `SESSION_<hash>` stream exists, from one
    /// lookup. A creation claim asks before any record exists, so this
    /// never reads the record, and never creates the stream whatever this
    /// handle's replica count: a cohort session must never get one.
    pub(crate) async fn own_stream_exists(&self) -> Result<bool> {
        off_stack(|| async { Ok(self.own_stream_messages().await?.is_some()) }).await
    }

    /// Whether the session's own `SESSION_<hash>` stream holds a message,
    /// from the same single lookup as [`Self::own_stream_exists`] and with
    /// the same promises: no record read, no stream created, no history
    /// decoded. A claim that tolerates an empty stream of its own asks this.
    pub(crate) async fn own_stream_holds_entries(&self) -> Result<bool> {
        off_stack(|| async {
            Ok(self
                .own_stream_messages()
                .await?
                .is_some_and(|held| held > 0))
        })
        .await
    }

    /// How many messages the session's own stream held when the lookup
    /// answered, or `None` when there is no such stream.
    async fn own_stream_messages(&self) -> Result<Option<u64>> {
        match self.jetstream.get_stream(&self.stream_name).await {
            Ok(stream) => Ok(Some(stream.cached_info().state.messages)),
            Err(error) if stream_missing(&error.kind()) => Ok(None),
            Err(error) => Err(error).with_context(|| {
                format!("failed to inspect session stream '{}'", self.stream_name)
            }),
        }
    }

    fn open_failure(&self) -> String {
        format!(
            "Failed to open existing JetStream log stream '{}' for session '{}' without a configured creation replica count",
            self.stream_name, self.session_id
        )
    }

    fn create_failure(&self, replicas: usize) -> String {
        format!(
            "Failed to create or open JetStream log stream '{}' for session '{}' with {} replicas",
            self.stream_name, self.session_id, replicas
        )
    }
}

/// A failed stream lookup as `get_or_create_stream` reports the same failure
/// of the same request, so callers that classify it see what they always
/// saw.
fn as_create_error(error: GetStreamError) -> CreateStreamError {
    match error.kind() {
        GetStreamErrorKind::JetStream(server) => CreateStreamError::from(server),
        GetStreamErrorKind::Request => match request_kind(&error) {
            Some(RequestErrorKind::NoResponders) => {
                CreateStreamError::new(CreateStreamErrorKind::JetStreamUnavailable)
            }
            Some(RequestErrorKind::TimedOut) => {
                CreateStreamError::new(CreateStreamErrorKind::TimedOut)
            }
            _ => CreateStreamError::with_source(CreateStreamErrorKind::Response, error),
        },
        GetStreamErrorKind::EmptyName => {
            CreateStreamError::new(CreateStreamErrorKind::EmptyStreamName)
        }
        GetStreamErrorKind::InvalidStreamName => {
            CreateStreamError::new(CreateStreamErrorKind::InvalidStreamName)
        }
    }
}

/// Why a lookup's request failed. async-nats keeps it only on the lookup
/// error's source.
// qual:allow(coupling, deh) reason: "async-nats keeps a failed request's kind only on the lookup error's source, typed as the JetStream context's RequestError."
fn request_kind(error: &GetStreamError) -> Option<RequestErrorKind> {
    error
        .source()?
        .downcast_ref::<RequestError>()
        .map(RequestError::kind)
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_nats::jetstream::{self, ErrorCode};

    fn lookup_failed(kind: RequestErrorKind) -> GetStreamError {
        GetStreamError::with_source(GetStreamErrorKind::Request, RequestError::new(kind))
    }

    #[test]
    fn a_failed_lookup_keeps_the_kind_get_or_create_gives_it() {
        let kind = |error: GetStreamError| as_create_error(error).kind();
        assert_eq!(
            kind(lookup_failed(RequestErrorKind::NoResponders)),
            CreateStreamErrorKind::JetStreamUnavailable
        );
        assert_eq!(
            kind(lookup_failed(RequestErrorKind::TimedOut)),
            CreateStreamErrorKind::TimedOut
        );
        assert_eq!(
            kind(lookup_failed(RequestErrorKind::Other)),
            CreateStreamErrorKind::Response
        );
        let server: jetstream::Error = serde_json::from_value(serde_json::json!({
            "code": 503,
            "err_code": ErrorCode::CLUSTER_NOT_AVAILABLE.0,
            "description": "unavailable",
        }))
        .unwrap();
        assert_eq!(
            kind(GetStreamError::new(GetStreamErrorKind::JetStream(
                server.clone()
            ))),
            CreateStreamErrorKind::JetStream(server)
        );
    }
}
