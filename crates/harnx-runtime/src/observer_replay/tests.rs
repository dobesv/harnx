use super::*;

fn metadata(archives: Vec<ArchiveBounds>) -> ReplayMetadata {
    let rows = [
        SessionLogEntry::Clear,
        SessionLogEntry::Compress {
            prompt: "summary".into(),
        },
    ];
    let raw: Vec<_> = rows
        .iter()
        .zip(1..)
        .map(|(entry, seq)| EntryDescriptor::classify(EntrySource::Raw(seq), entry, &[]))
        .collect();
    ReplayMetadata {
        effective: raw.clone(),
        raw,
        default_view_start: 0,
        compaction: None,
        archives,
        context_tokens: None,
        attention_sequence: 0,
        has_raw_unknown: false,
    }
}

#[test]
fn resolve_compaction_uses_recorded_archive_bounds() {
    let bounds = ArchiveBounds {
        compaction_seq: 2,
        from_seq: 1,
        earlier_compaction: None,
    };
    let mut metadata = metadata(vec![bounds]);
    resolve_compaction(&mut metadata).unwrap();
    assert_eq!(metadata.default_view_start, 2);
    let layout = metadata.compaction.unwrap();
    assert_eq!((layout.from_seq, layout.to_seq), (1, 1));
}

#[test]
fn resolve_compaction_fails_without_recorded_archive_bounds() {
    let mut metadata = metadata(Vec::new());
    let error = resolve_compaction(&mut metadata).unwrap_err();
    assert_eq!(
        error.to_string(),
        "Observer archive bounds missing for compaction 2"
    );
    assert!(metadata.compaction.is_none());
}

/// Discovering a session reads its log forward in a few requests, not one
/// per entry, and reads the metadata record only around the page.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn discovering_a_500_entry_cohort_session_reads_it_in_bulk() {
    use crate::nats_session_log::cohort_test_support::{broker, session_with_entries, ApiTap};
    use crate::nats_session_log::{DurableObserver, NatsSessionLog};
    use crate::nats_session_metadata::{SessionMetadataStore, SESSION_METADATA_BUCKET};

    let Some((server, js)) = broker().await else {
        return;
    };
    let (metadata, _) = session_with_entries(&js, 500).await;
    let log = NatsSessionLog::new(js.clone(), metadata.storage_key());
    let store = SessionMetadataStore::ensure(&js, 1).await.unwrap();
    let cut = DurableObserver::new(log, store, metadata.created_at)
        .capture_cut()
        .await
        .unwrap();
    let mut tap = ApiTap::start(server.url(), js.client()).await;

    let routed = tap
        .routed_by(async {
            let plan = ReplayPlan::discover(cut).await?;
            assert_eq!(plan.raw().len(), 500);
            anyhow::Ok(())
        })
        .await;

    let requests: Vec<_> = routed
        .iter()
        .filter(|message| message.subject.starts_with("$JS.API."))
        .collect();
    let names: Vec<_> = requests
        .iter()
        .map(|message| message.subject.as_str())
        .collect();
    assert!(
        requests.len() <= 30,
        "{} requests: {names:?}",
        requests.len()
    );
    assert!(
        !requests.iter().any(|message| {
            message.subject.starts_with("$JS.API.STREAM.MSG.GET.")
                && String::from_utf8_lossy(&message.payload).contains("next_by_subj")
        }),
        "a per-entry walk: {names:?}"
    );
    let record_stream = format!("KV_{SESSION_METADATA_BUCKET}");
    let record_reads = names
        .iter()
        .filter(|name| name.contains("GET") && name.ends_with(&record_stream))
        .count();
    assert!(record_reads <= 4, "{record_reads} record reads: {names:?}");
}

/// A cohort session of `entries` stored entries, then `last` after them,
/// and a cut over all of them.
async fn cohort_session(
    js: &async_nats::jetstream::Context,
    entries: u64,
    last: &[SessionLogEntry],
) -> (
    crate::nats_session_log::NatsSessionLog,
    crate::nats_session_log::ObserverCut,
) {
    use crate::nats_session_log::cohort_test_support::session_with_entries;
    use crate::nats_session_log::{serialize_entry, DurableObserver, NatsSessionLog};
    use crate::nats_session_metadata::SessionMetadataStore;

    let (metadata, location) = session_with_entries(js, entries).await;
    for (number, entry) in (entries + 1..).zip(last) {
        js.publish(
            location.entry_subject(number),
            serialize_entry(entry).unwrap().into(),
        )
        .await
        .unwrap()
        .await
        .unwrap();
    }
    let log = NatsSessionLog::new(js.clone(), metadata.storage_key());
    let store = SessionMetadataStore::ensure(js, 1).await.unwrap();
    let cut = DurableObserver::new(log.clone(), store, metadata.created_at)
        .capture_cut()
        .await
        .unwrap();
    (log, cut)
}

/// Every effective entry of `plan`, read in order through one reader.
async fn read_effective(plan: &ReplayPlan) -> Result<Vec<SessionLogEntry>> {
    let mut reader = plan.reader();
    let mut entries = Vec::new();
    for descriptor in plan.effective() {
        entries.push(reader.read_descriptor(descriptor).await?);
    }
    Ok(entries)
}

/// The effective entries canonical replay makes of the whole log.
async fn replayed(log: &crate::nats_session_log::NatsSessionLog) -> Vec<SessionLogEntry> {
    let raw = log.load_events_async().await.unwrap();
    harnx_core::session_reconstruct::apply_log_mutations_nats(&raw)
        .unwrap()
        .into_iter()
        .map(|(_, entry)| entry)
        .collect()
}

/// A plan over a cohort session, and a tap that sees only the requests made
/// after discovery.
struct Measured {
    _server: crate::nats_test_common::NatsServerHandle,
    log: crate::nats_session_log::NatsSessionLog,
    plan: ReplayPlan,
    tap: crate::nats_session_log::cohort_test_support::ApiTap,
}

/// [`Measured`] over [`cohort_session`]; `None` without a broker.
async fn measured(entries: u64, last: &[SessionLogEntry]) -> Option<Measured> {
    use crate::nats_session_log::cohort_test_support::{
        broker, consumers_gone, location_of, ApiTap,
    };

    let (server, js) = broker().await?;
    let (log, cut) = cohort_session(&js, entries, last).await;
    let plan = ReplayPlan::discover(cut).await.unwrap();
    // Discovery deletes its consumer in the background; that request must
    // not land among the measured ones.
    let stream = location_of(&js, &log).await.stream;
    consumers_gone(&js, &stream, "discovery cleaned up").await;
    let tap = ApiTap::start(server.url(), js.client()).await;
    Some(Measured {
        _server: server,
        log,
        plan,
        tap,
    })
}

/// Reading an edited log in effective order yields what canonical replay
/// does, and still reads it in bulk.
async fn assert_edited_pass_reads_in_bulk(edits: &[SessionLogEntry]) {
    let Some(mut measured) = measured(200, edits).await else {
        return;
    };
    let mut read = Vec::new();
    let requests = measured
        .tap
        .requests_of(async {
            read = read_effective(&measured.plan).await?;
            anyhow::Ok(())
        })
        .await;
    assert_eq!(read, replayed(&measured.log).await);
    assert!(
        requests.len() <= 25,
        "{} requests: {requests:?}",
        requests.len()
    );
}

/// An edit replacing `from..=to` with one assistant message per text.
fn replacing(from: usize, to: usize, texts: &[&str]) -> SessionLogEntry {
    let replacements = texts
        .iter()
        .map(|text| {
            serde_yaml::to_string(&SessionLogEntry::Message {
                id: None,
                role: harnx_core::message::MessageRole::Assistant,
                content: harnx_core::message::MessageContent::Text((*text).into()),
                timestamp: None,
                fence_token: None,
            })
            .unwrap()
        })
        .collect();
    SessionLogEntry::EditEntries {
        from,
        to,
        replacements,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reader_reads_a_later_edit_record_and_continues_forward() {
    assert_edited_pass_reads_in_bulk(&[replacing(5, 6, &["five", "six"])]).await;
}

/// An edit record far past the read-ahead but inside the batch it holds is
/// read by number, so the records the pass goes back for still come from
/// that batch: one read-ahead for the whole pass, not a second to reread it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_edit_record_in_the_held_batch_keeps_the_batch() {
    let edits = [replacing(5, 6, &["five", "six"])];
    let Some(mut measured) = measured(200, &edits).await else {
        return;
    };
    let mut read = Vec::new();
    let requests = measured
        .tap
        .requests_of(async {
            read = read_effective(&measured.plan).await?;
            anyhow::Ok(())
        })
        .await;
    assert_eq!(read, replayed(&measured.log).await);
    let consumers = requests
        .iter()
        .filter(|name| name.starts_with("CONSUMER.CREATE."))
        .count();
    assert_eq!(consumers, 1, "{requests:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reader_skips_a_deleted_range_in_bulk() {
    assert_edited_pass_reads_in_bulk(&[replacing(5, 150, &[])]).await;
}

/// Two edit records read one after the other move the read-ahead far past
/// the entries that follow them; the pass still reads those in bulk.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reader_reads_on_in_bulk_after_two_adjacent_edit_records() {
    assert_edited_pass_reads_in_bulk(&[replacing(5, 5, &["five"]), replacing(6, 6, &["six"])])
        .await;
}

/// Projecting a session reads its entries from one forward read: no
/// metadata record, and no request per entry.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn projecting_a_500_entry_session_reads_it_in_bulk() {
    use crate::nats_session_metadata::SESSION_METADATA_BUCKET;

    let Some(mut measured) = measured(500, &[]).await else {
        return;
    };
    let requests = measured
        .tap
        .requests_of(async {
            assert_eq!(read_effective(&measured.plan).await?.len(), 500);
            anyhow::Ok(())
        })
        .await;
    assert!(
        requests.len() <= 20,
        "{} requests: {requests:?}",
        requests.len()
    );
    let record_stream = format!("KV_{SESSION_METADATA_BUCKET}");
    assert!(
        !requests.iter().any(|name| name.contains(&record_stream)),
        "a metadata record read: {requests:?}"
    );
    // The first entry is read by number, and so is the entry the read-ahead
    // starts at, to find where it is in the stream.
    let lookups = requests
        .iter()
        .filter(|name| name.starts_with("STREAM.MSG.GET.") || name.starts_with("DIRECT.GET."))
        .count();
    assert!(lookups <= 2, "{lookups} lookups by number: {requests:?}");
}

/// A pass over 500 entries takes them in one pull, not one per 64.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_500_entry_pass_pulls_once() {
    let Some(mut measured) = measured(500, &[]).await else {
        return;
    };
    let requests = measured
        .tap
        .requests_of(async {
            read_effective(&measured.plan).await?;
            anyhow::Ok(())
        })
        .await;
    let pulls = requests
        .iter()
        .filter(|name| name.starts_with("CONSUMER.MSG.NEXT."))
        .count();
    // One pull, or two when the broker ends the pull with a status.
    assert!((1..=2).contains(&pulls), "{pulls} pulls: {requests:?}");
}

/// A record a hundred past the batch the read-ahead holds is read by
/// number: the read-through gap is not the batch size.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_record_100_past_the_held_batch_is_read_by_number() {
    let Some(mut measured) = measured(700, &[]).await else {
        return;
    };
    let plan = &measured.plan;
    let messages = measured
        .tap
        .routed_by(async {
            let mut reader = plan.reader();
            // The read-ahead starts at entry 3 and holds through 514.
            for index in (1..=10).chain([613]) {
                reader.read_descriptor(&plan.effective()[index]).await?;
            }
            anyhow::Ok(())
        })
        .await;
    let requests: Vec<_> = messages
        .iter()
        .filter_map(|message| {
            let name = message.subject.as_str().strip_prefix("$JS.API.")?;
            Some((
                name.to_owned(),
                String::from_utf8_lossy(&message.payload).into_owned(),
            ))
        })
        .collect();
    // The read-ahead may still be pulling or cleaning up in the background,
    // so look for the lookup by number rather than the last request.
    let (name, payload) = requests
        .iter()
        .rfind(|(name, _)| name.starts_with("STREAM.MSG.GET."))
        .expect("a lookup by number");
    assert!(name.starts_with("STREAM.MSG.GET."), "{requests:?}");
    assert!(payload.contains("last_by_subj"), "{requests:?}");
    assert!(payload.contains(".614\""), "{requests:?}");
    let consumers = requests
        .iter()
        .filter(|(name, _)| name.starts_with("CONSUMER.CREATE."))
        .count();
    assert_eq!(consumers, 1, "{requests:?}");
}

/// After a first long gap read by number, a second one to a record the
/// read-ahead already holds takes it from the batch: its bytes have
/// arrived, so neither another lookup nor a new read-ahead is needed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn records_in_the_held_batch_are_taken_from_it() {
    let Some(mut measured) = measured(200, &[]).await else {
        return;
    };
    let plan = &measured.plan;
    let mut read = Vec::new();
    let requests = measured
        .tap
        .requests_of(async {
            let mut reader = plan.reader();
            // Entry 2 by number, then a read-ahead from entry 3 that holds
            // the rest of the cut.
            for index in (1..=10).chain([109, 174]) {
                read.push(reader.read_descriptor(&plan.effective()[index]).await?);
            }
            anyhow::Ok(())
        })
        .await;
    let all = read_effective(plan).await.unwrap();
    let expected: Vec<_> = (1..=10)
        .chain([109, 174])
        .map(|index| all[index].clone())
        .collect();
    assert_eq!(read, expected);
    let lookups = requests
        .iter()
        .filter(|name| name.starts_with("STREAM.MSG.GET."))
        .count();
    let consumers = requests
        .iter()
        .filter(|name| name.starts_with("CONSUMER.CREATE."))
        .count();
    // Entry 2 by number, the read-ahead's lookup of its first entry, and
    // entry 110, the first long gap, by number.
    assert_eq!((lookups, consumers), (3, 1), "{requests:?}");
}

/// A reader that reads one record reads it by number and opens no consumer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reading_one_descriptor_makes_one_request() {
    let Some(mut measured) = measured(200, &[]).await else {
        return;
    };
    let plan = &measured.plan;
    let requests = measured
        .tap
        .requests_of(async {
            plan.reader()
                .read_descriptor(&plan.effective()[100])
                .await?;
            anyhow::Ok(())
        })
        .await;
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert!(
        !requests
            .iter()
            .any(|name| name.starts_with("CONSUMER.CREATE.")),
        "{requests:?}"
    );
}

/// Read the effective entries `keep` selects, in order, through one reader;
/// they must match the same entries read one at a time, and the pass must
/// stay within `budget` requests.
async fn assert_sparse_pass_reads_in_bulk(keep: fn(usize) -> bool, budget: usize) {
    let Some(mut measured) = measured(500, &[]).await else {
        return;
    };
    let plan = &measured.plan;
    let selected: Vec<_> = plan
        .effective()
        .iter()
        .enumerate()
        .filter(|(index, _)| keep(*index))
        .map(|(_, descriptor)| descriptor)
        .collect();
    let mut read = Vec::new();
    let requests = measured
        .tap
        .requests_of(async {
            let mut reader = plan.reader();
            for descriptor in &selected {
                read.push(reader.read_descriptor(descriptor).await?);
            }
            anyhow::Ok(())
        })
        .await;
    let mut expected = Vec::new();
    for descriptor in &selected {
        expected.push(plan.reader().read_descriptor(descriptor).await.unwrap());
    }
    assert_eq!(read, expected);
    assert!(
        requests.len() <= budget,
        "{} requests: {requests:?}",
        requests.len()
    );
}

/// A pass that leaves out one entry in five, as a transcript leaves out
/// turn ends, still reads the log in bulk.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pass_that_skips_every_fifth_entry_reads_in_bulk() {
    assert_sparse_pass_reads_in_bulk(|index| index % 5 != 4, 25).await;
}

/// A pass that reads every other entry still reads the log in bulk.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pass_that_reads_every_other_entry_reads_in_bulk() {
    assert_sparse_pass_reads_in_bulk(|index| index % 2 == 0, 25).await;
}

/// A pass that reads only one entry in five, as the usage controls read
/// turn ends, still reads the log in bulk.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pass_that_reads_every_fifth_entry_reads_in_bulk() {
    assert_sparse_pass_reads_in_bulk(|index| index % 5 == 4, 25).await;
}

/// A reader that reads two records a short step apart reads both by number
/// and opens no consumer: only a third step in a row starts a read-ahead.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_short_steps_are_read_by_number() {
    let Some(mut measured) = measured(200, &[]).await else {
        return;
    };
    let plan = &measured.plan;
    let requests = measured
        .tap
        .requests_of(async {
            let mut reader = plan.reader();
            reader.read_descriptor(&plan.effective()[100]).await?;
            reader.read_descriptor(&plan.effective()[105]).await?;
            anyhow::Ok(())
        })
        .await;
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert!(
        requests
            .iter()
            .all(|name| name.starts_with("STREAM.MSG.GET.")),
        "{requests:?}"
    );
}

/// An edit record close behind the entries it edits is pulled through on the
/// way; the pass goes back for the entries after the edit and reads them in
/// bulk again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reader_reads_on_in_bulk_after_a_nearby_edit_record() {
    let Some(mut measured) = measured(40, &[replacing(5, 5, &["five"])]).await else {
        return;
    };
    let mut read = Vec::new();
    let requests = measured
        .tap
        .requests_of(async {
            read = read_effective(&measured.plan).await?;
            anyhow::Ok(())
        })
        .await;
    assert_eq!(read, replayed(&measured.log).await);
    assert!(
        requests.len() <= 15,
        "{} requests: {requests:?}",
        requests.len()
    );
}

/// A legacy stream that loses a record below a plan's cut keeps its
/// incarnation, so the plan's identity checks pass. Advanced, the plan
/// would still name the lost record and every pass reading it back would
/// fail; the advance fails instead, and a read from the start, which steps
/// over the hole, reads the transcript.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_legacy_plan_is_not_advanced_past_a_deleted_record() {
    use crate::nats_session_log::cohort_test_support::{
        broker, create_record, new_id, record, AGENT,
    };
    use crate::nats_session_log::{stream_name_for_session, DurableObserver, NatsSessionLog};
    use crate::nats_session_metadata::SessionMetadataStore;
    use crate::session_log_layout::SessionLogLayout;

    let Some((_server, js)) = broker().await else {
        return;
    };
    let message = |text: &str| SessionLogEntry::Message {
        id: Some(text.into()),
        role: harnx_core::message::MessageRole::User,
        content: harnx_core::message::MessageContent::Text(text.into()),
        timestamp: None,
        fence_token: None,
    };
    let id = new_id();
    let log = NatsSessionLog::for_agent(js.clone(), AGENT, &id).with_replicas(1);
    for number in 1..=6 {
        log.append_event_async(&message(&number.to_string()))
            .await
            .unwrap();
    }
    let metadata = record(AGENT, &id, SessionLogLayout::Legacy);
    create_record(&js, &metadata).await;
    let store = SessionMetadataStore::ensure(&js, 1).await.unwrap();
    let mut observer = DurableObserver::new(log.clone(), store, metadata.created_at);
    let plan = ReplayPlan::discover(observer.capture_cut().await.unwrap())
        .await
        .unwrap();
    let stream = js
        .get_stream(stream_name_for_session(log.storage_key()))
        .await
        .unwrap();
    assert!(stream.delete_message(3).await.unwrap());
    log.append_event_async(&message("7")).await.unwrap();
    let cut = observer.capture_cut().await.unwrap();

    let error = advanced(&plan, cut.clone()).await.err().unwrap();

    assert!(error.is::<RetainedEntriesChanged>(), "{error:#}");
    let fresh = ReplayPlan::discover(cut).await.unwrap();
    let sequences: Vec<u64> = fresh
        .raw()
        .iter()
        .map(|row| row.source.sequence())
        .collect();
    assert_eq!(sequences, [1, 2, 4, 5, 6, 7]);
    assert_eq!(read_effective(&fresh).await.unwrap().len(), 6);
    let again = advanced(&fresh, observer.capture_cut().await.unwrap())
        .await
        .unwrap();
    assert_eq!(again.raw().len(), 6);
}

/// A plan of a legacy session with no stream yet advances to a cut that
/// pinned a first, still empty stream. Nothing is scanned, so the advance
/// checks that stream itself: one deleted since the cut is not adopted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_empty_first_stream_deleted_before_the_advance_is_not_adopted() {
    use crate::nats_session_log::cohort_test_support::{
        broker, create_record, new_id, record, AGENT,
    };
    use crate::nats_session_log::{
        stream_name_for_session, subject_for_session, DurableObserver, NatsSessionLog,
        ObserverIdentityLost,
    };
    use crate::nats_session_metadata::SessionMetadataStore;
    use crate::session_log_layout::SessionLogLayout;

    let Some((_server, js)) = broker().await else {
        return;
    };
    let id = new_id();
    let log = NatsSessionLog::for_agent(js.clone(), AGENT, &id).with_replicas(1);
    let metadata = record(AGENT, &id, SessionLogLayout::Legacy);
    create_record(&js, &metadata).await;
    let store = SessionMetadataStore::ensure(&js, 1).await.unwrap();
    let mut observer = DurableObserver::new(log.clone(), store, metadata.created_at);
    let mut plan = ReplayPlan::discover(observer.capture_cut().await.unwrap())
        .await
        .unwrap();
    assert!(plan.cut().identity().log.is_none(), "no stream yet");
    let stream = stream_name_for_session(log.storage_key());
    js.create_stream(async_nats::jetstream::stream::Config {
        name: stream.clone(),
        subjects: vec![subject_for_session(log.storage_key())],
        ..Default::default()
    })
    .await
    .unwrap();
    let cut = observer.capture_cut().await.unwrap();
    assert!(cut.identity().log.is_some(), "the empty stream is pinned");
    assert_eq!(cut.upper_sequence(), 0);
    js.delete_stream(&stream).await.unwrap();

    let error = plan
        .advance(cut)
        .await
        .expect_err("the pinned stream is gone");

    assert!(
        matches!(
            error.downcast_ref::<ObserverIdentityLost>(),
            Some(ObserverIdentityLost::StreamChanged)
        ),
        "{error:#}"
    );
    assert!(plan.cut().identity().log.is_none(), "the plan is unchanged");
}
