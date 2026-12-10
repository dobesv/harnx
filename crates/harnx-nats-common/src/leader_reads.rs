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
use anyhow::{bail, ensure, Context, Result};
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
/// Pages are sorted by subject and requested by offset, so a subject created
/// or removed between two page requests shifts the later pages: one subject
/// is listed twice, or one is skipped. To see a shift, each page after the
/// first is requested one subject early, at the number of subjects listed so
/// far less one, and must begin at the last subject listed: a page that
/// begins after it means a subject before the offset was removed and the
/// page may have skipped one, and a page that begins before it means one was
/// created there. A page that adds no subject before the listing reaches its
/// total, a page whose total differs from the first page's, and a listing
/// that does not end with that total are changes too. A changed listing is
/// listed again, up to
/// [`SUBJECT_LISTING_ATTEMPTS`] times in all, and then fails. A listing of
/// one page, 100,000 subjects, makes one request and cannot change.
///
/// A subject that existed for the whole listing is in the result. One created
/// after the listing started may still be missing, so a caller deciding a
/// delete must not take the listing as proof that such a subject does not
/// exist.
pub async fn subjects(
    js: &jetstream::Context,
    stream: &str,
    filter: &str,
) -> Result<BTreeMap<String, u64>> {
    subjects_from(stream, filter, |offset| {
        subject_page(js, stream, filter, offset)
    })
    .await
}

/// How many times [`subjects`] lists a stream whose pages disagree before it
/// gives up. A listing only disagrees when subjects come and go during it, so
/// a few attempts settle anything short of a stream that changes constantly.
const SUBJECT_LISTING_ATTEMPTS: usize = 3;

/// [`subjects`], with `fetch(offset)` requesting the page at `offset`.
async fn subjects_from<F, Fut>(
    stream: &str,
    filter: &str,
    mut fetch: F,
) -> Result<BTreeMap<String, u64>>
where
    F: FnMut(usize) -> Fut,
    Fut: Future<Output = Result<SubjectPage>>,
{
    for _ in 0..SUBJECT_LISTING_ATTEMPTS {
        if let Some(listed) = subject_listing(stream, filter, &mut fetch).await? {
            return Ok(listed);
        }
    }
    bail!(
        "the subjects of stream {stream} matching {filter} changed while they were listed, \
         {SUBJECT_LISTING_ATTEMPTS} times in a row"
    )
}

/// One pass over the pages, or `None` when the listing changed while it
/// was paged.
async fn subject_listing<F, Fut>(
    stream: &str,
    filter: &str,
    fetch: &mut F,
) -> Result<Option<BTreeMap<String, u64>>>
where
    F: FnMut(usize) -> Fut,
    Fut: Future<Output = Result<SubjectPage>>,
{
    let mut listed = BTreeMap::new();
    let mut total = None;
    loop {
        let offset = listed.len().saturating_sub(1);
        let page = fetch(offset)
            .await
            .with_context(|| format!("list the subjects of stream {stream} matching {filter}"))?;
        ensure!(
            answered_by_leader(page.cluster.as_ref()),
            "stream {stream} has no leader"
        );
        if *total.get_or_insert(page.total) != page.total {
            return Ok(None);
        }
        let subjects = page.state.subjects.unwrap_or_default();
        let first_page = listed.is_empty();
        if !first_page && !begins_at_last_listed(&listed, &subjects) {
            return Ok(None);
        }
        let before = listed.len();
        listed.extend(subjects);
        let added = listed.len() - before;
        if listed.len() >= page.total || (first_page && added == 0) {
            return Ok((listed.len() == page.total).then_some(listed));
        }
        if added == 0 {
            return Ok(None);
        }
    }
}

/// Whether `page`, requested one subject before the end of `listed`, begins
/// at the last subject listed, as it does when nothing changed: the server
/// sorts the subjects by their bytes before it cuts a page, which is the
/// order `listed` keeps them in. Every other subject of such a page sorts
/// after everything listed, so it repeats that one subject and no other.
fn begins_at_last_listed(listed: &BTreeMap<String, u64>, page: &HashMap<String, u64>) -> bool {
    let last_listed = listed.keys().next_back();
    last_listed.is_some() && page.keys().min() == last_listed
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

    /// A page reporting `total` subjects in all and holding `subjects`, one
    /// message each, with no cluster: a server running the stream on its own.
    fn page(total: usize, subjects: &[&str]) -> SubjectPage {
        let subjects: HashMap<&str, u64> = subjects.iter().map(|subject| (*subject, 1)).collect();
        serde_json::from_value(serde_json::json!({
            "total": total,
            "state": {"subjects": subjects},
        }))
        .unwrap()
    }

    /// Lists through `subjects_from`, answering each page request with the
    /// next of `pages`. Returns the listing and the offset of every request.
    async fn list_pages(pages: Vec<SubjectPage>) -> (Result<BTreeMap<String, u64>>, Vec<usize>) {
        let mut pages = pages.into_iter();
        let mut offsets = Vec::new();
        let listed = subjects_from("S", "f.>", |offset| {
            offsets.push(offset);
            let page = pages.next().context("no page left in the script");
            std::future::ready(page)
        })
        .await;
        (listed, offsets)
    }

    fn names(listed: &BTreeMap<String, u64>) -> Vec<&str> {
        listed.keys().map(String::as_str).collect()
    }

    #[tokio::test]
    async fn pages_that_agree_are_returned_from_one_listing() {
        let (listed, offsets) = list_pages(vec![page(3, &["a", "b"]), page(3, &["b", "c"])]).await;
        assert_eq!(names(&listed.unwrap()), ["a", "b", "c"]);
        assert_eq!(offsets, [0, 1]);
    }

    #[tokio::test]
    async fn a_one_page_listing_makes_one_request_at_offset_zero() {
        let (listed, offsets) = list_pages(vec![page(2, &["a", "b"])]).await;
        assert_eq!(names(&listed.unwrap()), ["a", "b"]);
        assert_eq!(offsets, [0]);
    }

    #[tokio::test]
    async fn a_subject_removed_between_pages_is_listed_again() {
        let (listed, offsets) = list_pages(vec![
            page(3, &["a", "b"]),
            page(2, &["c"]),
            page(2, &["a", "c"]),
        ])
        .await;
        assert_eq!(names(&listed.unwrap()), ["a", "c"]);
        assert_eq!(offsets, [0, 1, 0]);
    }

    /// Page size two over a, b, c, d: the first page is [a, b]. Then `a` is
    /// removed and `e` created, so the next page starts at `c` and holds
    /// nothing already listed. Without the overlap the page at offset 2
    /// would hold [d, e] and the listing would agree with the total while
    /// lacking `c`.
    #[tokio::test]
    async fn a_removal_and_a_creation_between_pages_are_listed_again() {
        let (listed, offsets) = list_pages(vec![
            page(4, &["a", "b"]),
            page(4, &["c", "d"]),
            page(4, &["b", "c"]),
            page(4, &["c", "d"]),
            page(4, &["d", "e"]),
        ])
        .await;
        assert_eq!(names(&listed.unwrap()), ["b", "c", "d", "e"]);
        assert_eq!(offsets, [0, 1, 0, 1, 2]);
    }

    /// A subject created before the offset, with another removed after it,
    /// shifts the page right: it repeats both subjects of the first page.
    #[tokio::test]
    async fn a_page_that_overlaps_by_two_subjects_is_listed_again() {
        let (listed, offsets) = list_pages(vec![
            page(3, &["b", "c"]),
            page(3, &["b", "c"]),
            page(3, &["a", "b"]),
            page(3, &["b", "c"]),
        ])
        .await;
        assert_eq!(names(&listed.unwrap()), ["a", "b", "c"]);
        assert_eq!(offsets, [0, 1, 0, 1]);
    }

    /// Page size three over a to f: the first page is [a, b, c]. Then `c` is
    /// removed and `a0` created, so the page at offset 2 is [b, d, e]. It
    /// repeats one listed subject, but not the last one, and taking it would
    /// keep `c` and leave out `a0` while agreeing with the total.
    #[tokio::test]
    async fn a_page_that_begins_before_the_last_listed_subject_is_listed_again() {
        let (listed, offsets) = list_pages(vec![
            page(6, &["a", "b", "c"]),
            page(6, &["b", "d", "e"]),
            page(6, &["a", "a0", "b"]),
            page(6, &["b", "d", "e"]),
            page(6, &["e", "f"]),
        ])
        .await;
        assert_eq!(names(&listed.unwrap()), ["a", "a0", "b", "d", "e", "f"]);
        assert_eq!(offsets, [0, 2, 0, 2, 4]);
    }

    #[tokio::test]
    async fn a_page_that_adds_no_subject_is_listed_again() {
        let (listed, offsets) = list_pages(vec![
            page(3, &["a", "b"]),
            page(3, &["b"]),
            page(3, &["a", "b", "c"]),
        ])
        .await;
        assert_eq!(names(&listed.unwrap()), ["a", "b", "c"]);
        assert_eq!(offsets, [0, 1, 0]);
    }

    #[tokio::test]
    async fn a_listing_that_never_settles_fails() {
        let unsettled = (0..SUBJECT_LISTING_ATTEMPTS)
            .flat_map(|_| [page(3, &["a", "b"]), page(2, &["c"])])
            .collect();
        let (listed, offsets) = list_pages(unsettled).await;
        let error = format!("{:#}", listed.unwrap_err());
        assert!(
            error.contains("changed while they were listed"),
            "unexpected error: {error}"
        );
        assert_eq!(offsets, [0, 1].repeat(SUBJECT_LISTING_ATTEMPTS));
        assert_eq!(SUBJECT_LISTING_ATTEMPTS, 3);
    }

    #[tokio::test]
    async fn a_page_that_names_no_leader_fails_without_a_retry() {
        let leaderless: SubjectPage = serde_json::from_value(serde_json::json!({
            "total": 1,
            "cluster": {},
            "state": {"subjects": {"a": 1}},
        }))
        .unwrap();
        let (listed, offsets) = list_pages(vec![leaderless, page(1, &["a"])]).await;
        let error = format!("{:#}", listed.unwrap_err());
        assert!(error.contains("has no leader"), "unexpected error: {error}");
        assert_eq!(offsets, [0]);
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
