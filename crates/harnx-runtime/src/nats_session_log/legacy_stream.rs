//! Opening a legacy session's own `SESSION_<hash>` stream.

use super::by_layout::off_stack;
use super::cohort;
use super::location::{
    known_cohort, record_state_for_creation, KnownCohort, LogLocation, RecordState,
};
use super::{NatsSessionLog, DUPLICATE_WINDOW};
use crate::nats_admin::{delete_stream_missing, stream_missing};
use anyhow::{anyhow, Context as _, Result};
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
    ///
    /// Every path that creates a session's own stream comes through here.
    /// A session this process knows as cohort never gets one: its stream is
    /// opened, in case the session was made again as legacy elsewhere, and
    /// never created. A missing one is reported by what the process knows
    /// ([`Self::missing_known_cohort`]), on every handle. A handle without a
    /// replica count only opens, and for any other session reports a
    /// missing stream as the lookup's stream-not-found error. A handle with
    /// one creates a missing stream only after a fresh read of the record
    /// ([`Self::create_unless_recorded_elsewhere`]).
    pub(super) async fn ensure_stream(&self) -> Result<Stream> {
        let known = known_cohort(&self.jetstream, &self.session_id);
        match (self.creation_replicas, known) {
            (Some(replicas), None) => self.find_or_create_stream(replicas).await,
            (None, None) => self
                .jetstream
                .get_stream(&self.stream_name)
                .await
                .with_context(|| self.open_failure()),
            (_, Some(known)) => match self.look_up_stream().await? {
                Ok(stream) => Ok(stream),
                Err(_missing) => Err(self.missing_known_cohort(known)),
            },
        }
    }

    /// [`Self::ensure_stream`] for a handle that may create the stream, on a
    /// session this process doesn't know as cohort. An existing stream costs
    /// the one lookup.
    async fn find_or_create_stream(&self, replicas: usize) -> Result<Stream> {
        if let Ok(stream) = self.look_up_stream().await? {
            return Ok(stream);
        }
        off_stack(|| self.create_unless_recorded_elsewhere(replicas)).await
    }

    /// Create the session's missing stream only when a fresh read of its
    /// record says legacy, or finds no record and no deletion marker: a log
    /// used without a record, or without the metadata bucket, is legacy. A
    /// record naming a cohort location means the caller's legacy answer is
    /// stale. A deletion marker means the session was deleted, whatever its
    /// layout was, and a process that never read its record would otherwise
    /// start a stream for it that nothing deletes until the orphan sweep.
    async fn create_unless_recorded_elsewhere(&self, replicas: usize) -> Result<Stream> {
        match record_state_for_creation(&self.jetstream, &self.session_id).await? {
            RecordState::Live(LogLocation::Legacy) | RecordState::Never => {
                // Ask the cache again, which makes no request. Another task
                // in this process may have cached a newer cohort record
                // while this read was in flight. And when this read found
                // no record and no marker for a session the cache knew as
                // cohort, the cache now holds it as deleted, though the
                // read's own answer says it never had a record.
                if let Some(known) = known_cohort(&self.jetstream, &self.session_id) {
                    return Err(self.missing_known_cohort(known));
                }
            }
            RecordState::Live(LogLocation::Cohort(_)) => {
                return Err(self.missing_known_cohort(KnownCohort::Located))
            }
            RecordState::Deleted => return Err(self.missing_known_cohort(KnownCohort::Deleted)),
        }
        self.create_and_check_record_again(replicas).await
    }

    /// [`Self::create_unless_recorded_elsewhere`] once its record read has
    /// allowed the stream, then a second read of the record. A creator of a
    /// cohort record looks for this stream after its write, and this read
    /// comes after the create, so of the two at least one sees the other:
    /// when the record read here precedes the record's write, that creator's
    /// lookup follows this create and makes its record legacy. A cohort
    /// record found here means the session is cohort and this stream must
    /// not stay. When the second read fails, the stream is removed too if it
    /// is still empty: a later call would find it and use it as the legacy
    /// log without reading the record, and a legacy session's empty stream
    /// is created again on its next use.
    async fn create_and_check_record_again(&self, replicas: usize) -> Result<Stream> {
        let stream = self
            .jetstream
            .get_or_create_stream(StreamConfig {
                name: self.stream_name.clone(),
                subjects: vec![self.subject.clone()],
                retention: RetentionPolicy::Limits,
                duplicate_window: DUPLICATE_WINDOW,
                num_replicas: replicas,
                ..Default::default()
            })
            .await
            .with_context(|| self.create_failure(replicas))?;
        match record_state_for_creation(&self.jetstream, &self.session_id).await {
            Ok(RecordState::Live(LogLocation::Cohort(_))) => {
                self.withdraw_stream_beside_cohort_record().await;
                Err(self.missing_known_cohort(KnownCohort::Located))
            }
            Ok(
                RecordState::Live(LogLocation::Legacy) | RecordState::Never | RecordState::Deleted,
            ) => Ok(stream),
            Err(error) => {
                if let Err(cleanup) = self.remove_unwritten_own_stream().await {
                    log::warn!("{cleanup:#}");
                }
                Err(error)
            }
        }
    }

    /// Remove the session's own stream, which this handle's
    /// `get_or_create_stream` created or found, when the record read after
    /// it names a cohort location. One that holds messages may be a split
    /// log, with the session's entries in two places: unless the record's
    /// creator has made the record legacy since that read, an operator has
    /// to look, so it is logged as an error and left.
    async fn withdraw_stream_beside_cohort_record(&self) {
        match self.remove_unwritten_own_stream().await {
            Ok(None) => {}
            Ok(Some(held)) => log::error!(
                "Session '{}' had a cohort record, and its own stream '{}' holds {held} messages; leaving the stream in place. This may be a split log: check the session's record",
                self.session_id,
                self.stream_name
            ),
            Err(error) => log::warn!("{error:#}"),
        }
    }

    /// Look the session's own stream up and delete it if it holds no
    /// messages. The lookup comes right before the delete, so only a
    /// message appended in that one round trip can be lost with it. Answers
    /// how many messages a stream it left in place held, and `None` when
    /// there is no stream any more; a stream already gone is the outcome
    /// wanted. Never reads the record and never creates a stream.
    async fn remove_unwritten_own_stream(&self) -> Result<Option<u64>> {
        off_stack(|| async {
            match self.own_stream_messages().await? {
                None => Ok(None),
                Some(held) if held > 0 => Ok(Some(held)),
                Some(_) => match self.jetstream.delete_stream(&self.stream_name).await {
                    Ok(_) => Ok(None),
                    Err(error) if delete_stream_missing(&error.kind()) => Ok(None),
                    Err(error) => Err(error).with_context(|| {
                        format!(
                            "failed to delete the empty stream '{}' of session '{}'",
                            self.stream_name, self.session_id
                        )
                    }),
                },
            }
        })
        .await
    }

    /// Why the session's own stream is missing and won't be created, for a
    /// session this process knows as cohort or whose record a fresh read
    /// just found. When its record is gone, it reads as legacy but was
    /// deleted. When the record names a cohort location, the caller's legacy
    /// answer is stale, and the error says so without saying the session
    /// ended, so an append's layout retry reads the record again.
    fn missing_known_cohort(&self, known: KnownCohort) -> anyhow::Error {
        match known {
            KnownCohort::Deleted => cohort::deleted(&self.session_id),
            KnownCohort::Located => anyhow!(
                "Session '{}' was taken for legacy, but its log is in a cohort stream: read its record again",
                self.session_id
            ),
        }
    }

    /// The session's own stream for a read that needs it and never creates
    /// it, once a fresh read of the record said legacy. A missing stream is
    /// the lookup's stream-not-found error, unless this process knows the
    /// session as cohort, as [`Self::ensure_stream`] reports it.
    pub(super) async fn required_own_stream(&self) -> Result<Stream> {
        match self.jetstream.get_stream(&self.stream_name).await {
            Ok(stream) => Ok(stream),
            Err(missing) if stream_missing(&missing.kind()) => {
                Err(self.missing_own_stream(missing))
            }
            Err(error) => Err(error.into()),
        }
    }

    /// [`Self::required_own_stream`]'s error for a missing stream, from the
    /// lookup's error `missing`.
    pub(super) fn missing_own_stream(&self, missing: GetStreamError) -> anyhow::Error {
        match known_cohort(&self.jetstream, &self.session_id) {
            Some(known) => self.missing_known_cohort(known),
            None => missing.into(),
        }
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
    use crate::nats_session_log::cohort_test_support::{broker, create_record, new_id, record};
    use crate::nats_session_log::location::{resolve, Freshness};
    use crate::nats_session_log::{LogEnded, LogEndedError};
    use crate::nats_session_metadata::{metadata_key, SESSION_METADATA_BUCKET};
    use crate::session_log_layout::SessionLogLayout;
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

    /// A caller's check of the cache found nothing, and by the time its
    /// record read finds no record and no marker, another read in this
    /// process has cached the session as cohort. The session was deleted:
    /// it gets no stream of its own. The test removes every message at the
    /// record's key, as an expired marker leaves it, and reads the record
    /// itself before calling the creation step, as the other read would.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_session_cached_as_cohort_gets_no_stream_once_its_marker_is_gone() {
        let Some((_server, js)) = broker().await else {
            return;
        };
        let metadata = record("agent/a", &new_id(), SessionLogLayout::Cohort);
        create_record(&js, &metadata).await;
        let key = metadata.storage_key();
        let log = NatsSessionLog::new_with_replicas(js.clone(), key.clone(), 1);
        let cohort = resolve(&js, &key, Freshness::Fresh).await.unwrap();
        assert!(matches!(cohort, LogLocation::Cohort(_)), "{cohort:?}");
        js.get_stream(format!("KV_{SESSION_METADATA_BUCKET}"))
            .await
            .unwrap()
            .purge()
            .filter(format!(
                "$KV.{SESSION_METADATA_BUCKET}.{}",
                metadata_key(&key)
            ))
            .await
            .unwrap();

        let error = log.create_unless_recorded_elsewhere(1).await.unwrap_err();

        let ended = error
            .downcast_ref::<LogEndedError>()
            .unwrap_or_else(|| panic!("not refused as deleted: {error:#}"));
        assert_eq!(ended.ended, LogEnded::Deleted, "{error:#}");
        assert!(!log.own_stream_exists().await.unwrap());
    }

    /// The record read before the create said legacy or found nothing, and
    /// a cohort record was written before the create. The record read after
    /// the create finds it: the session gets no stream of its own and the
    /// caller is told to read the record again.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_cohort_record_written_before_the_create_removes_the_new_stream() {
        let Some((_server, js)) = broker().await else {
            return;
        };
        let metadata = record("agent/a", &new_id(), SessionLogLayout::Cohort);
        create_record(&js, &metadata).await;
        let log = NatsSessionLog::new_with_replicas(js.clone(), metadata.storage_key(), 1);

        let error = log.create_and_check_record_again(1).await.unwrap_err();

        assert!(
            error
                .to_string()
                .contains("was taken for legacy, but its log is in a cohort stream"),
            "{error:#}"
        );
        assert!(!log.own_stream_exists().await.unwrap());
    }

    /// A legacy record, or none, found after the create keeps the stream.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_legacy_record_or_none_after_the_create_keeps_the_stream() {
        let Some((_server, js)) = broker().await else {
            return;
        };
        let legacy = record("agent/a", &new_id(), SessionLogLayout::Legacy);
        create_record(&js, &legacy).await;
        let unrecorded = record("agent/a", &new_id(), SessionLogLayout::Cohort);
        for key in [legacy.storage_key(), unrecorded.storage_key()] {
            let log = NatsSessionLog::new_with_replicas(js.clone(), key.clone(), 1);

            let stream = log.create_and_check_record_again(1).await.unwrap();

            assert_eq!(stream.cached_info().config.name, log.stream_name, "{key}");
            assert!(log.own_stream_exists().await.unwrap(), "{key}");
        }
    }

    /// The stream creator's cleanup removes an empty stream of the
    /// session's own, leaves one that holds a message and says how many it
    /// holds, and has nothing to do when there is none.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn removing_an_unwritten_own_stream_keeps_one_that_holds_a_message() {
        let Some((_server, js)) = broker().await else {
            return;
        };
        let empty = NatsSessionLog::new_with_replicas(js.clone(), new_id(), 1);
        empty.ensure_log_async().await.unwrap();
        assert_eq!(empty.remove_unwritten_own_stream().await.unwrap(), None);
        assert!(!empty.own_stream_exists().await.unwrap());

        let written = NatsSessionLog::new_with_replicas(js.clone(), new_id(), 1);
        written
            .append_event_async(&crate::nats_session_log::fenced_tests::user("kept"))
            .await
            .unwrap();
        assert_eq!(
            written.remove_unwritten_own_stream().await.unwrap(),
            Some(1)
        );
        assert!(written.own_stream_holds_entries().await.unwrap());

        let missing = NatsSessionLog::new_with_replicas(js.clone(), new_id(), 1);
        assert_eq!(missing.remove_unwritten_own_stream().await.unwrap(), None);
        assert!(!missing.own_stream_exists().await.unwrap());
    }
}
