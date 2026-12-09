//! KV reads that only the stream leader answers.
//!
//! async-nats creates KV buckets with `allow_direct`, and `kv::Store::get` and
//! `kv::Store::entry` then make direct gets, which NATS lets a follower answer
//! from whatever it has applied so far. On a replicated bucket, a read made
//! right after a write, by the writer or by whoever it handed the work to, can
//! miss that write. These reads go through `STREAM.MSG.GET` instead, which only
//! the stream leader answers, so they see every acknowledged write. The request
//! doesn't depend on the bucket's `allow_direct`, so it holds for buckets that
//! already exist with it on.
//!
//! While the stream has no leader the request is refused, so the read fails
//! rather than reporting the key missing.
//!
//! A subject listing goes through `STREAM.INFO`, which every replica answers
//! from its own store while the stream has no leader, naming none in the
//! answer. [`subjects`] refuses such a page rather than take it as the list,
//! and [`answered_by_leader`] tells any other `STREAM.INFO` answer apart.
use anyhow::{ensure, Context, Result};
use async_nats::jetstream::{
    self, kv,
    message::StreamMessage,
    response::Response,
    stream::{ClusterInfo, LastRawMessageError, LastRawMessageErrorKind},
    ErrorCode,
};
use async_nats::HeaderMap;
use bytes::Bytes;
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use tokio::time::Instant;

/// The latest revision of `key`, which may be a delete or purge marker.
pub async fn entry(store: &kv::Store, key: &str) -> Result<Option<kv::Entry>> {
    // The leader takes this subject as a filter, so a wildcard in a key would
    // answer with some other key's revision.
    ensure!(
        is_valid_key(key),
        "invalid key {key} in bucket {}",
        store.name
    );
    Ok(entry_matching_with_headers(store, key)
        .await?
        .map(|read| read.entry))
}

/// [`entry`] as one answer with the headers of the same stored message, so a
/// caller can judge one revision's payload, revision, timestamp and headers
/// (its `Nats-TTL`, say) together instead of from two reads that a write in
/// between could make disagree. `leader_reads` does no extra decoding or
/// filtering, though `async-nats` has already decoded the wire headers into a
/// [`HeaderMap`] (single-value/last-wins on duplicate header names, not
/// lossless raw wire bytes). A message stored without headers answers with an
/// empty map, which says only that the message carries no headers.
pub async fn entry_with_headers(store: &kv::Store, key: &str) -> Result<Option<EntryWithHeaders>> {
    ensure!(
        is_valid_key(key),
        "invalid key {key} in bucket {}",
        store.name
    );
    entry_matching_with_headers(store, key).await
}

/// A leader-read [`kv::Entry`] plus the headers of the very message that
/// revision was written by.
pub struct EntryWithHeaders {
    pub entry: kv::Entry,
    pub headers: HeaderMap,
}

/// The latest revision, which may be a delete or purge marker, of whichever
/// key matches `pattern`: a key some of whose dot-separated tokens are `*`,
/// each standing for any one token. The entry names the key that matched.
///
/// The leader answers with the most recently written of every matching key,
/// so callers use this only where at most one key can match.
pub async fn entry_matching(store: &kv::Store, pattern: &str) -> Result<Option<kv::Entry>> {
    Ok(entry_matching_with_headers(store, pattern)
        .await?
        .map(|read| read.entry))
}

/// As [`entry_matching`], but the answer also carries the `async-nats`-decoded
/// [`HeaderMap`] of the message the entry was decoded from. Private because a
/// wildcard read learns its key only from the answer, while a header-bearing
/// read is for a key the caller already knows.
async fn entry_matching_with_headers(
    store: &kv::Store,
    pattern: &str,
) -> Result<Option<EntryWithHeaders>> {
    // A token that only contains a `*`, or a `>`, would match keys the
    // caller never meant.
    ensure!(
        pattern
            .split('.')
            .all(|token| token == "*" || (!token.is_empty() && is_valid_key(token))),
        "invalid key pattern {pattern} in bucket {}",
        store.name
    );
    let subject = format!("{}{pattern}", store.prefix);
    let message = match store.stream.get_last_raw_message_by_subject(&subject).await {
        Ok(message) => message,
        Err(error) if matches!(error.kind(), LastRawMessageErrorKind::NoMessageFound) => {
            return Ok(None);
        }
        Err(error) => {
            return Err(error)
                .with_context(|| format!("read key {pattern} from bucket {}", store.name));
        }
    };
    let key = message
        .subject
        .strip_prefix(store.prefix.as_str())
        .unwrap_or(pattern)
        .to_owned();
    let operation = operation(&message);
    Ok(Some(EntryWithHeaders {
        entry: kv::Entry {
            bucket: store.name.clone(),
            key,
            operation,
            value: message.payload,
            revision: message.sequence,
            delta: 0,
            created: message.time,
            seen_current: false,
        },
        headers: message.headers,
    }))
}

/// `key`'s value, or `None` once it has been deleted or purged, as
/// `kv::Store::get` answers.
pub async fn get(store: &kv::Store, key: &str) -> Result<Option<Bytes>> {
    Ok(entry(store, key)
        .await?
        .filter(|entry| entry.operation == kv::Operation::Put)
        .map(|entry| entry.value))
}

/// Whether a `STREAM.INFO` answer that reported `cluster` came from the
/// stream's leader. A server running the stream on its own names itself as
/// the leader, and one that reports no cluster at all has no other replica
/// to lag it. A cluster with no leader, or an empty one, means a replica
/// answered from its own store.
pub fn answered_by_leader(cluster: Option<&ClusterInfo>) -> bool {
    cluster.is_none_or(|cluster| {
        cluster
            .leader
            .as_deref()
            .is_some_and(|leader| !leader.is_empty())
    })
}

/// Every subject of `stream` that matches `filter`, with how many messages
/// each holds, as the stream leader lists them. A stream that does not
/// exist fails with the server's refusal; a page that names no leader fails
/// as well, so a lagging replica's list is never taken as the answer.
///
/// Pages are sorted by subject and requested by offset. A subject created
/// between two page requests shifts the next page and lists one subject
/// twice; one removed between them shifts a later subject behind the offset,
/// and that subject is not listed at all. Either needs more than one page,
/// 100,000 subjects. A caller deciding a delete must therefore not take the
/// listing as proof that a subject it did not return does not exist.
pub async fn subjects(
    js: &jetstream::Context,
    stream: &str,
    filter: &str,
) -> Result<BTreeMap<String, u64>> {
    let mut listed = BTreeMap::new();
    let mut offset = 0;
    loop {
        let page = subject_page(js, stream, filter, offset)
            .await
            .with_context(|| format!("list the subjects of stream {stream} matching {filter}"))?;
        ensure!(
            answered_by_leader(page.cluster.as_ref()),
            "stream {stream} has no leader"
        );
        let subjects = page.state.subjects.unwrap_or_default();
        offset += subjects.len();
        let listed_all = subjects.is_empty() || offset >= page.total;
        listed.extend(subjects);
        if listed_all {
            return Ok(listed);
        }
    }
}

async fn subject_page(
    js: &jetstream::Context,
    stream: &str,
    filter: &str,
    offset: usize,
) -> Result<SubjectPage> {
    let request = serde_json::json!({"subjects_filter": filter, "offset": offset});
    match js
        .request(format!("STREAM.INFO.{stream}"), &request)
        .await?
    {
        Response::Ok(page) => Ok(page),
        Response::Err { error } => Err(error.into()),
    }
}

/// One page of a stream's subjects, as `STREAM.INFO` lists them.
#[derive(Deserialize)]
struct SubjectPage {
    /// How many subjects match the filter across every page.
    #[serde(default)]
    total: usize,
    cluster: Option<ClusterInfo>,
    #[serde(default)]
    state: PageState,
}

#[derive(Default, Deserialize)]
struct PageState {
    #[serde(default)]
    subjects: Option<HashMap<String, u64>>,
}

/// Retry a leader read while its failure is transient, for as long as
/// [`crate::recovery::read`] retries. Nothing answers a read while the stream
/// elects a leader, where a follower used to, and an election is over in
/// seconds. A stream that doesn't exist fails the same way every time.
pub async fn retry_transient<T, F, Fut>(operation: F) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T>>,
{
    let deadline = Instant::now() + crate::recovery::RECOVERY_TIMEOUT;
    retry_transient_until(deadline, operation).await
}

/// As [`retry_transient`], but stop at the caller's absolute deadline.
pub async fn retry_transient_until<T, F, Fut>(deadline: Instant, operation: F) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T>>,
{
    crate::recovery::retry_until(deadline, operation, is_transient).await
}

/// Whether a failed read may succeed when retried: the request went
/// unanswered, or the cluster said the stream is unavailable for now.
fn is_transient(error: &anyhow::Error) -> bool {
    let Some(read) = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<LastRawMessageError>())
    else {
        return false;
    };
    match read.kind() {
        LastRawMessageErrorKind::Other => true,
        LastRawMessageErrorKind::JetStream(error) => {
            [ErrorCode::CLUSTER_NOT_AVAILABLE, ErrorCode::STREAM_OFFLINE]
                .contains(&error.error_code())
        }
        LastRawMessageErrorKind::NoMessageFound | LastRawMessageErrorKind::InvalidSubject => false,
    }
}

/// What a revision did to its key: the shared decoder, on this message's
/// headers. The server marks a key it removed itself, for an age limit say,
/// with a marker reason rather than the KV operation header.
fn operation(message: &StreamMessage) -> kv::Operation {
    crate::markers::operation(Some(&message.headers))
}

/// The keys `kv::Store` itself accepts.
fn is_valid_key(key: &str) -> bool {
    !key.is_empty()
        && !key.starts_with('.')
        && !key.ends_with('.')
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-/_=.".contains(&byte))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused_with(err_code: u64) -> anyhow::Error {
        let error: async_nats::jetstream::Error = serde_json::from_value(serde_json::json!({
            "code": 503,
            "err_code": err_code,
            "description": "refused by the test",
        }))
        .unwrap();
        anyhow::Error::new(LastRawMessageError::new(
            LastRawMessageErrorKind::JetStream(error),
        ))
        .context("read key k from bucket b")
    }

    #[test]
    fn unanswered_and_unavailable_reads_are_retried() {
        let unanswered =
            anyhow::Error::new(LastRawMessageError::new(LastRawMessageErrorKind::Other))
                .context("read key k from bucket b");
        assert!(is_transient(&unanswered));
        assert!(is_transient(&refused_with(10008)));
        assert!(is_transient(&refused_with(10118)));
    }

    /// Whether a page parsed from `json` is the leader's.
    fn page_is_leaders(json: serde_json::Value) -> bool {
        let page: SubjectPage = serde_json::from_value(json).unwrap();
        answered_by_leader(page.cluster.as_ref())
    }

    #[test]
    fn a_page_whose_cluster_names_no_leader_is_not_the_leaders() {
        assert!(!page_is_leaders(serde_json::json!({"cluster": {}})));
        assert!(!page_is_leaders(
            serde_json::json!({"cluster": {"leader": ""}})
        ));
    }

    #[test]
    fn a_page_without_a_cluster_or_naming_a_leader_is_the_leaders() {
        assert!(page_is_leaders(serde_json::json!({"total": 0})));
        assert!(page_is_leaders(
            serde_json::json!({"cluster": {"leader": "n1"}})
        ));
    }

    #[test]
    fn a_missing_stream_or_an_invalid_key_fails_at_once() {
        assert!(!is_transient(&refused_with(10059)));
        assert!(!is_transient(&anyhow::Error::new(
            LastRawMessageError::new(LastRawMessageErrorKind::InvalidSubject)
        )));
        assert!(!is_transient(&anyhow::anyhow!(
            "invalid key k* in bucket b"
        )));
    }
}
