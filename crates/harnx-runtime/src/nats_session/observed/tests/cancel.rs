use super::*;
use crate::nats_session::cohort_layout_support::forwarded_pull;
use crate::nats_session::interrupt::InterruptOutcome;
use crate::nats_session_log::{DurableObserver, ObserverCut};
use crate::session_log_layout::CohortLocation;
use bytes::Bytes;
use futures_util::StreamExt;
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Mutex,
};

/// Proxies the session's JetStream API and refuses raw reads of entries
/// below the gate's tail, forwarding everything else; when asked to, it
/// lets reads below the tail through until the tail has been read. On a stream of the
/// session's own, the reads it gates are `STREAM.MSG.GET`s by stream
/// sequence, which is the entry number, and forward reads, each counted
/// once by the sequence its consumer starts at; on a cohort log, they are
/// gets of an entry's subject or of the next message under the session's
/// prefix, and the get of the newest message under the prefix, which finds
/// the tail as stream info does on the other layout, passes uncounted (see
/// [`EntryNumbers`]). A cohort forward read gets its first entry by subject
/// before it opens its consumer, and is counted by that get. When the tail
/// entry's read is answered, or a forward read that will reach it is
/// about to open, the gate appends the injection first, so the stop's first
/// append deterministically loses its compare-and-set on the log's tail, on
/// either layout.
struct ReadGate {
    task: tokio::task::JoinHandle<()>,
    seen: Arc<GateRecord>,
}

/// What a [`ReadGate`] has counted and done, shared with its proxy task.
#[derive(Default)]
struct GateRecord {
    reads: Mutex<Vec<u64>>,
    injected: AtomicBool,
    /// How many reads had been counted when the injection landed.
    reads_before_injection: AtomicUsize,
}

impl Drop for ReadGate {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Where the gated session's entries are, and so how a raw read names one.
/// A stream-per-session read asks for a stream sequence, which is the entry
/// number, and finds the tail from the stream's info. A cohort read asks for
/// an entry's subject, or for the next message under the session's prefix,
/// whose number only the answer carries, and finds the tail by asking for the
/// newest message under the prefix.
struct EntryNumbers(Option<CohortLocation>);

/// What one `STREAM.MSG.GET` asks for.
enum RawRead {
    /// The entry with this number.
    Entry(u64),
    /// The first message at or after a stream sequence; its entry number is
    /// in the answer.
    Next,
    /// The newest entry of a cohort log: the counterpart of the stream info
    /// a stream-per-session log reads its tail from, which the gate does not
    /// count either. Counting it would also fire the injection early: the
    /// cut a test captures after starting the gate probes the tail too, so
    /// the suffix would land before the stop even began.
    Tail,
}

impl EntryNumbers {
    async fn of(session: &NatsSession) -> Self {
        let record = session
            .metadata_store
            .get(&session.storage_key)
            .await
            .unwrap()
            .unwrap();
        Self(crate::nats_session_metadata::session_log_location(&record.metadata).unwrap())
    }

    fn read(&self, query: &serde_json::Value) -> RawRead {
        let Some(location) = &self.0 else {
            let seq = query["seq"].as_u64();
            return RawRead::Entry(seq.expect("stop reads explicit physical sequence"));
        };
        if query["next_by_subj"].is_string() {
            return RawRead::Next;
        }
        let subject = query["last_by_subj"]
            .as_str()
            .expect("cohort reads by subject");
        if subject == location.entries_filter() {
            return RawRead::Tail;
        }
        RawRead::Entry(
            location
                .entry_number(subject)
                .expect("an entry of the session"),
        )
    }

    /// The entry a forward read of the session's entries starts at, from
    /// its `CONSUMER.CREATE` request, and whether the read is still to be
    /// counted. On a stream of the session's own the consumer starts at the
    /// entry number. A cohort consumer starts at a shared stream's sequence;
    /// its read got its first entry, `last_entry`, by subject just before,
    /// which counted it.
    fn consumer_start(
        &self,
        query: &serde_json::Value,
        last_entry: Option<u64>,
    ) -> Option<(u64, bool)> {
        let config = &query["config"];
        match &self.0 {
            None => config["opt_start_seq"].as_u64().map(|start| (start, true)),
            Some(location) => {
                let filter = config["filter_subject"].as_str()?;
                (filter == location.entries_filter()).then_some((last_entry?, false))
            }
        }
    }

    /// The entry a `STREAM.MSG.GET` answer holds, if it holds one.
    fn answered(&self, payload: &[u8]) -> Option<u64> {
        let body: serde_json::Value = serde_json::from_slice(payload).ok()?;
        let subject = body["message"]["subject"].as_str()?;
        self.0.as_ref()?.entry_number(subject)
    }

    /// The refusal of a read below the tail. A cohort read retries 10008 for
    /// seconds before giving up, so it is refused with a code no reader
    /// retries; the stream-per-session reader is refused as before.
    fn refusal_payload(&self) -> Bytes {
        let err_code = if self.0.is_some() { 10999 } else { 10008 };
        serde_json::to_vec(&serde_json::json!({"error": {
            "code": 503, "err_code": err_code,
            "description": "historical raw reads are unavailable"
        }}))
        .unwrap()
        .into()
    }
}

/// What the gate does with one proxied request.
struct GateState {
    numbers: EntryNumbers,
    log: NatsSessionLog,
    tail: u64,
    injection: Vec<SessionLogEntry>,
    initial: bool,
    seen: Arc<GateRecord>,
    /// The entry the last answered get returned.
    last_entry: Option<u64>,
}

impl GateState {
    async fn answer(&mut self, client: &async_nats::Client, suffix: &str, request: Bytes) -> Bytes {
        let forward = |request| async move {
            client
                .request(format!("$JS.API.{suffix}"), request)
                .await
                .unwrap()
                .payload
        };
        if suffix.starts_with("CONSUMER.CREATE.") {
            if let Some(refusal) = self.open_consumer(&request).await {
                return refusal;
            }
            return forward(request).await;
        }
        if !suffix.starts_with("STREAM.MSG.GET.") {
            return forward(request).await;
        }
        let query: serde_json::Value = serde_json::from_slice(&request).unwrap();
        let number = match self.numbers.read(&query) {
            RawRead::Tail => return forward(request).await,
            RawRead::Entry(number) if self.refused(number) => {
                self.seen.reads.lock().unwrap().push(number);
                return self.numbers.refusal_payload();
            }
            RawRead::Entry(number) => Some(number),
            RawRead::Next => None,
        };
        let payload = forward(request).await;
        let Some(number) = number.or_else(|| self.numbers.answered(&payload)) else {
            return payload;
        };
        self.seen.reads.lock().unwrap().push(number);
        if self.refused(number) {
            return self.numbers.refusal_payload();
        }
        self.last_entry = Some(number);
        if number == self.tail {
            self.inject().await;
        }
        payload
    }

    /// Count a forward read that is about to open its consumer, refuse it
    /// as a get of its first entry would be, and make the injection first
    /// when the read will reach the tail. `Some` is the refusal.
    async fn open_consumer(&mut self, request: &[u8]) -> Option<Bytes> {
        let query: serde_json::Value = serde_json::from_slice(request).unwrap();
        let (start, uncounted) = self.numbers.consumer_start(&query, self.last_entry)?;
        if uncounted {
            self.seen.reads.lock().unwrap().push(start);
            if self.refused(start) {
                return Some(self.numbers.refusal_payload());
            }
        }
        if start <= self.tail {
            self.inject().await;
        }
        None
    }

    /// Append the injection, once.
    async fn inject(&mut self) {
        if self.seen.injected.swap(true, Ordering::SeqCst) {
            return;
        }
        let counted = self.seen.reads.lock().unwrap().len();
        self.seen
            .reads_before_injection
            .store(counted, Ordering::SeqCst);
        for entry in &self.injection {
            self.log.append_event_async(entry).await.unwrap();
        }
        self.initial = false;
    }

    fn refused(&self, number: u64) -> bool {
        number < self.tail && !self.initial
    }
}

impl ReadGate {
    async fn start(
        session: &mut NatsSession,
        log: NatsSessionLog,
        tail: u64,
        injection: Vec<SessionLogEntry>,
        allow_initial_prefix: bool,
    ) -> Self {
        let client = session.client.clone();
        let mut requests = client.subscribe("CANCEL_TEST.>").await.unwrap();
        client.flush().await.unwrap();
        let seen = Arc::new(GateRecord::default());
        let mut state = GateState {
            numbers: EntryNumbers::of(session).await,
            log,
            tail,
            injection,
            initial: allow_initial_prefix,
            seen: seen.clone(),
            last_entry: None,
        };
        let task = tokio::spawn(async move {
            while let Some(request) = requests.next().await {
                let suffix = request
                    .subject
                    .as_str()
                    .strip_prefix("CANCEL_TEST.")
                    .unwrap();
                if forwarded_pull(&client, suffix, &request).await {
                    continue;
                }
                let payload = state.answer(&client, suffix, request.payload).await;
                client
                    .publish(request.reply.unwrap(), payload)
                    .await
                    .unwrap();
            }
        });
        session.jetstream =
            async_nats::jetstream::with_prefix(session.client.clone(), "CANCEL_TEST");
        Self { task, seen }
    }

    fn sequences(&self) -> Vec<u64> {
        self.seen.reads.lock().unwrap().clone()
    }

    /// The reads counted after the injection landed.
    fn sequences_after_injection(&self) -> Vec<u64> {
        assert!(
            self.seen.injected.load(Ordering::SeqCst),
            "the injection landed"
        );
        let reads = self.sequences();
        reads[self.seen.reads_before_injection.load(Ordering::SeqCst)..].to_vec()
    }
}

pub(super) async fn cut(session: &NatsSession) -> ObserverCut {
    let metadata = session
        .metadata_store
        .get(&session.storage_key)
        .await
        .unwrap()
        .unwrap()
        .metadata;
    DurableObserver::new(
        NatsSessionLog::new(session.jetstream.clone(), session.storage_key.clone()),
        session.metadata_store.clone(),
        metadata.created_at,
    )
    .capture_cut()
    .await
    .unwrap()
}

async fn seed(log: &NatsSessionLog, rows: u64) {
    for seq in 1..=rows {
        log.append_event_async(&message(
            &format!("history-{seq}"),
            MessageRole::User,
            "history",
        ))
        .await
        .unwrap();
    }
}

async fn long_history_fixture(name: &str) -> (NatsServerHandle, NatsSession, NatsSessionLog) {
    let fixture = fixture(name).await;
    seed(&fixture.2, 2_000).await;
    fixture
}

/// [`long_history_fixture`] on a stream of its own, whose messages can be
/// deleted one at a time.
async fn legacy_long_history_fixture(
    name: &str,
) -> (NatsServerHandle, NatsSession, NatsSessionLog) {
    let fixture = legacy_fixture(name).await;
    seed(&fixture.2, 2_000).await;
    fixture
}

/// `budget: None` runs the production stop with its real deadline. A test
/// whose harness appends a large suffix inside that window passes its own.
async fn stop_with_suffix(
    session: &mut NatsSession,
    log: &NatsSessionLog,
    suffix: Vec<SessionLogEntry>,
    reason: &str,
    budget: Option<Duration>,
) -> (ReadGate, anyhow::Result<InterruptOutcome>) {
    let gate = ReadGate::start(session, log.clone(), 2_000, suffix, false).await;
    let expected = cut(session).await;
    let result = match budget {
        None => {
            session
                .interrupt_observed_session(Some(&expected), reason)
                .await
        }
        Some(budget) => {
            session
                .interrupt_observed_session_within(Some(&expected), reason, budget)
                .await
        }
    };
    (gate, result)
}

async fn long_stop(pinned: bool) {
    let (_server, mut session, log) = long_history_fixture("long-stop").await;

    let gate = ReadGate::start(&mut session, log.clone(), 2_000, vec![], false).await;
    let expected = if pinned {
        Some(cut(&session).await)
    } else {
        None
    };
    let result = session
        .interrupt_observed_session(expected.as_ref(), "regression")
        .await;
    assert!(
        matches!(result, Ok(InterruptOutcome::Accepted { cancel_seq: 2_001 })),
        "healthy-tail cancellation must not read old history: {result:?}; raw reads {:?}",
        gate.sequences()
    );
    assert_eq!(gate.sequences(), vec![2_000]);
    let again = session
        .interrupt_observed_session(expected.as_ref(), "again")
        .await
        .unwrap();
    assert_eq!(
        again,
        InterruptOutcome::AlreadyInterrupted { cancel_seq: 2_001 }
    );
    assert_eq!(gate.sequences(), vec![2_000, 2_001]);
    assert!(matches!(
        log.last_entry_async().await.unwrap(),
        Some((
            2_001,
            SessionLogEntry::Cancel {
                cancellation_id: Some(_),
                ..
            }
        ))
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn observed_session_cancel_pinned_ignores_unreadable_long_prefix() {
    long_stop(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn observed_session_cancel_unpinned_ignores_unreadable_long_prefix() {
    long_stop(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn observed_session_cancel_conflict_reads_only_newer_suffix_and_reuses_id() {
    let (_server, mut session, log) = legacy_long_history_fixture("stop-conflict").await;

    let mut publishes = session
        .client
        .subscribe(format!("sessions.{}.log", session.storage_key))
        .await
        .unwrap();
    session.client.flush().await.unwrap();
    let (gate, result) = stop_with_suffix(
        &mut session,
        &log,
        vec![message("queued", MessageRole::User, "queued input")],
        "conflict",
        None,
    )
    .await;
    assert_eq!(
        result.unwrap(),
        InterruptOutcome::Accepted { cancel_seq: 2_002 }
    );
    assert!(gate.seen.injected.load(Ordering::SeqCst));
    assert_eq!(gate.sequences(), vec![2_000, 2_001]);
    let mut ids = Vec::new();
    for _ in 0..3 {
        let wire = tokio::time::timeout(Duration::from_secs(2), publishes.next())
            .await
            .unwrap()
            .unwrap();
        let entry: SessionLogEntry = serde_yaml::from_slice(&wire.payload).unwrap();
        if let SessionLogEntry::Cancel {
            cancellation_id: Some(id),
            ..
        } = entry
        {
            assert_eq!(
                wire.headers
                    .as_ref()
                    .unwrap()
                    .get("Nats-Msg-Id")
                    .unwrap()
                    .as_str(),
                id
            );
            ids.push(id);
        }
    }
    assert_eq!(ids.len(), 2, "one rejected CAS and one accepted append");
    assert_eq!(
        ids[0], ids[1],
        "one stable cancellation identity across conflicts"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn observed_session_cancel_conflict_terminal_with_nonuser_suffix_is_idle() {
    let (_server, mut session, log) = legacy_long_history_fixture("stop-terminal").await;

    let (gate, result) = stop_with_suffix(
        &mut session,
        &log,
        vec![
            terminal(2_000),
            message("late", MessageRole::Assistant, "late reply"),
        ],
        "conflict",
        None,
    )
    .await;
    assert_eq!(result.unwrap(), InterruptOutcome::Idle);
    assert_eq!(
        gate.sequences(),
        vec![2_000, 2_001],
        "the tail, then one forward read of the suffix"
    );
    assert_eq!(log.last_entry_async().await.unwrap().unwrap().0, 2_002);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn observed_prompt_cancel_uncompacted_conflict_advances_suffix_and_recognizes_own_receipt() {
    let (_server, mut session, log) = fixture("prompt-stop-conflict").await;
    seed(&log, 64).await;
    let gate = ReadGate::start(
        &mut session,
        log.clone(),
        64,
        vec![SessionLogEntry::cancel_request(
            "prompt-stop:1".into(),
            "same request".into(),
        )],
        true,
    )
    .await;
    let session = session.with_observer_reads_pinned(None).await.unwrap();
    let result = session
        .interrupt_observed_prompt(1, "lost-ack receipt")
        .await;
    assert_eq!(
        result.unwrap(),
        InterruptOutcome::Accepted { cancel_seq: 65 }
    );
    let reads = gate.sequences_after_injection();
    assert!(
        reads.iter().all(|seq| *seq > 64),
        "old prefix refetched after CAS: {reads:?}"
    );
    assert_eq!(log.last_entry_async().await.unwrap().unwrap().0, 65);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn observed_session_cancel_conflict_folds_terminal_across_bounded_windows() {
    let (_server, mut session, log) = legacy_long_history_fixture("stop-pages").await;

    let suffix = paged_conflict_suffix();
    // The gate appends all 1,002 suffix rows before answering the tail read,
    // then every suffix read takes two broker hops through the proxy. Both are
    // harness costs inside the stop's window: on a loaded host they alone ate
    // over half the production two-second budget. Deadline adherence is pinned
    // by the long-prefix tests; this one proves window paging and folding.
    let (gate, result) = stop_with_suffix(
        &mut session,
        &log,
        suffix,
        "paged conflict",
        Some(Duration::from_secs(60)),
    )
    .await;
    assert_eq!(
        result.unwrap(),
        InterruptOutcome::AlreadyInterrupted { cancel_seq: 2_001 }
    );
    assert_eq!(
        gate.sequences(),
        vec![2_000, 2_001, 3_001],
        "the tail, then the suffix in two bounded pages"
    );
    assert_eq!(log.last_entry_async().await.unwrap().unwrap().0, 3_002);
}

/// Another caller's `Cancel` and the 1,001 rows of a wind-up behind it: more
/// than one bounded window of suffix for a stop to fold.
fn paged_conflict_suffix() -> Vec<SessionLogEntry> {
    let mut suffix = vec![SessionLogEntry::cancel_request(
        "other-stop".into(),
        "another caller".into(),
    )];
    for seq in 0..1_001 {
        suffix.push(message(
            &format!("wind-up-{seq}"),
            MessageRole::Assistant,
            "wind-up",
        ));
    }
    suffix
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cohort_session_stop_conflict_reads_nothing_below_the_tail_across_bounded_windows() {
    let (_server, mut session, log) = long_history_fixture("cohort-stop-pages").await;
    let suffix = paged_conflict_suffix();
    let suffix_len = suffix.len();
    // The budget covers the harness's own appends, as in the legacy twin.
    let (gate, result) = stop_with_suffix(
        &mut session,
        &log,
        suffix,
        "paged conflict",
        Some(Duration::from_secs(60)),
    )
    .await;
    assert_eq!(
        result.unwrap(),
        InterruptOutcome::AlreadyInterrupted { cancel_seq: 2_001 }
    );
    assert_eq!(log.last_entry_async().await.unwrap().unwrap().0, 3_002);
    let reads = gate.sequences();
    assert_eq!(reads.first(), Some(&2_000), "the stop starts at the tail");
    assert!(
        reads.iter().all(|number| *number >= 2_000),
        "the stop read history below its tail: {reads:?}"
    );
    let mut folded = reads.clone();
    folded.dedup();
    assert_eq!(
        folded,
        [2_000, 2_001, 3_001, 3_002],
        "the tail, then the suffix in two bounded pages"
    );
    // Past the starting tail, the first conflict page gets its first entry by
    // subject and reads the rest from a consumer; the second, two entries
    // long, reads each by number. The cohort append reads entry 2,001 before
    // it gives up on its fence, to tell a write of its own whose
    // acknowledgement was lost from another writer's. One more is allowed as
    // slack, so the bound states the cost without pinning the append's exact
    // requests.
    assert!(
        reads.len() - 1 <= 4,
        "{} entry reads for a {suffix_len}-entry suffix",
        reads.len() - 1
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cohort_session_stop_conflict_publishes_one_cancel_with_the_sessions_message_id() {
    let (_server, mut session, log) = long_history_fixture("cohort-stop-conflict").await;
    let location = crate::nats_session::cohort_layout_support::location_of_session(&session).await;
    let storage_key = session.storage_key.clone();
    let mut publishes = session
        .client
        .subscribe(location.entries_filter())
        .await
        .unwrap();
    session.client.flush().await.unwrap();
    let (gate, result) = stop_with_suffix(
        &mut session,
        &log,
        vec![message("queued", MessageRole::User, "queued input")],
        "conflict",
        None,
    )
    .await;
    assert_eq!(
        result.unwrap(),
        InterruptOutcome::Accepted { cancel_seq: 2_002 }
    );
    let reads = gate.sequences();
    assert!(
        reads.iter().all(|number| *number >= 2_000),
        "the stop read history below its tail: {reads:?}"
    );
    // The cohort append reads the moved tail before it publishes, so its lost
    // race never reaches the wire: the only Cancel published is the one stored.
    let mut cancels = Vec::new();
    while let Ok(Some(wire)) =
        tokio::time::timeout(Duration::from_millis(500), publishes.next()).await
    {
        let entry: SessionLogEntry = serde_yaml::from_slice(&wire.payload).unwrap();
        if let SessionLogEntry::Cancel {
            cancellation_id: Some(id),
            ..
        } = entry
        {
            let header = wire.headers.as_ref().and_then(|h| h.get("Nats-Msg-Id"));
            cancels.push((id, header.map(|value| value.as_str().to_owned())));
        }
    }
    assert_eq!(cancels.len(), 1, "one Cancel on the wire: {cancels:?}");
    let (id, message_id) = &cancels[0];
    assert_eq!(
        message_id.as_deref(),
        Some(location.message_id(&storage_key, id).as_str()),
        "the message id names the session and incarnation as well"
    );
    assert!(matches!(
        log.last_entry_async().await.unwrap(),
        Some((2_002, SessionLogEntry::Cancel { cancellation_id: Some(stored), .. })) if &stored == id
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn observed_session_cancel_rejects_recreated_stream_for_explicit_and_handle_pins() {
    for explicit in [true, false] {
        let (_server, session, log) = legacy_fixture("stop-recreated").await;
        seed(&log, 2).await;
        let expected = cut(&session).await;
        let session = session
            .with_observer_reads_pinned(Some(&expected))
            .await
            .unwrap();
        session
            .jetstream
            .delete_stream(crate::nats_session_log::stream_name_for_session(
                log.storage_key(),
            ))
            .await
            .unwrap();
        log.append_event_async(&message(
            "replacement",
            MessageRole::User,
            "another incarnation",
        ))
        .await
        .unwrap();
        let result = session
            .interrupt_observed_session(explicit.then_some(&expected), "stale stop")
            .await;
        assert!(
            result.is_err(),
            "old stop must not bind replacement stream: {result:?}"
        );
        assert_eq!(
            log.last_entry_async().await.unwrap().unwrap().0,
            1,
            "no Cancel in replacement"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn observed_session_cancel_fences_physical_tail_after_last_row_deleted() {
    let (_server, mut session, log) = legacy_long_history_fixture("stop-tail-gap").await;

    let stream = session
        .jetstream
        .get_stream(crate::nats_session_log::stream_name_for_session(
            log.storage_key(),
        ))
        .await
        .unwrap();
    assert!(stream.delete_message(2_000).await.unwrap());
    let gate = ReadGate::start(&mut session, log.clone(), 1_999, vec![], false).await;
    let expected = cut(&session).await;
    assert_eq!(expected.retained_tail(), 1_999);
    assert_eq!(expected.upper_sequence(), 2_000);
    let result = session
        .interrupt_observed_session(Some(&expected), "deleted physical tail")
        .await;
    assert_eq!(
        result.unwrap(),
        InterruptOutcome::Accepted { cancel_seq: 2_001 }
    );
    assert_eq!(gate.sequences(), vec![1_999]);
    assert!(matches!(
        log.last_entry_async().await.unwrap(),
        Some((2_001, SessionLogEntry::Cancel { .. }))
    ));
}
