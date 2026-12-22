use super::super::{intent_key, AdmissionAuthority, AdmissionView, InvocationAdmission};
use crate::nats_session_log::cohort_test_support::{broker, ApiTap};
use crate::nats_session_metadata::SessionMetadataStore;
use crate::nats_test_common::NatsServerHandle;
use chrono::Utc;
use harnx_core::message::{MessageContent, MessageRole};
use harnx_core::session::SessionLogEntry;
use std::collections::HashSet;

const STORAGE: &str = "agent/scan-session";
const MSG_GET: &str = "STREAM.MSG.GET.KV_harnx_sessions";

fn user_row(seq: u64, id: &str) -> (u64, SessionLogEntry) {
    (
        seq,
        SessionLogEntry::Message {
            id: Some(id.to_owned()),
            role: MessageRole::User,
            content: MessageContent::Text("prompt".into()),
            timestamp: None,
            fence_token: None,
        },
    )
}

async fn store() -> Option<(NatsServerHandle, SessionMetadataStore, async_nats::Client)> {
    let (server, js) = broker().await?;
    let store = SessionMetadataStore::ensure(&js, 1).await.unwrap();
    Some((server, store, js.client()))
}

async fn record_admission(store: &SessionMetadataStore, invocation: &str) {
    let admission = InvocationAdmission::new(
        &AdmissionAuthority::External {
            admitted_at: Utc::now(),
        },
        invocation.to_owned(),
        None,
        None,
    );
    store
        .kv_store()
        .put(
            intent_key(STORAGE, invocation),
            serde_json::to_vec(&admission).unwrap().into(),
        )
        .await
        .unwrap();
}

/// User rows `prompt-1..` at sequences `1..`, each bound to the invocation
/// `bound_to` names for it, with an admission record for every invocation
/// named in `recorded`.
async fn bound_rows(
    store: &SessionMetadataStore,
    bound_to: &[&str],
    recorded: &[&str],
) -> Vec<(u64, SessionLogEntry)> {
    for invocation in recorded.iter().collect::<HashSet<_>>() {
        record_admission(store, invocation).await;
    }
    let mut rows = Vec::new();
    for (index, invocation) in bound_to.iter().enumerate() {
        let prompt = format!("prompt-{}", index + 1);
        store
            .bind_prompt_admission(STORAGE, &prompt, invocation)
            .await
            .unwrap();
        rows.push(user_row(index as u64 + 1, &prompt));
    }
    rows
}

async fn scan(
    store: &SessionMetadataStore,
    rows: &[(u64, SessionLogEntry)],
    invocation: &str,
) -> anyhow::Result<Option<u64>> {
    store
        .invocation_prompt_seq_view(STORAGE, invocation, AdmissionView::Materialized(rows))
        .await
}

/// The most session-bucket reads the broker held unanswered at once while
/// `messages` were routed.
fn most_reads_in_flight(messages: &[async_nats::Message]) -> usize {
    let mut waiting = HashSet::new();
    let mut most = 0;
    for message in messages {
        if message.subject.as_str() == format!("$JS.API.{MSG_GET}") {
            waiting.insert(message.reply.clone().expect("a request").to_string());
            most = most.max(waiting.len());
        } else {
            waiting.remove(message.subject.as_str());
        }
    }
    most
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn newest_prompt_bound_to_the_invocation_wins() {
    let Some((_server, store, _)) = store().await else {
        return;
    };
    let mut rows = bound_rows(&store, &["A", "B", "A", "C"], &["A", "B", "C"]).await;
    assert_eq!(scan(&store, &rows, "A").await.unwrap(), Some(3));
    assert_eq!(scan(&store, &rows, "C").await.unwrap(), Some(4));
    // A row whose id is the invocation id is its own prompt.
    rows.push(user_row(5, "A"));
    assert_eq!(scan(&store, &rows, "A").await.unwrap(), Some(5));
    assert_eq!(scan(&store, &rows, "D").await.unwrap(), None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_binding_without_its_admission_record_does_not_count() {
    let Some((_server, store, _)) = store().await else {
        return;
    };
    let mut rows = vec![user_row(1, "A")];
    rows.extend(
        bound_rows(&store, &["A", "A"], &[])
            .await
            .into_iter()
            .map(|(seq, entry)| (seq + 1, entry)),
    );
    // Neither bound prompt counts without A's record; the row named A does.
    assert_eq!(scan(&store, &rows, "A").await.unwrap(), Some(1));
    record_admission(&store, "A").await;
    assert_eq!(scan(&store, &rows, "A").await.unwrap(), Some(3));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_newest_match_reads_one_binding() {
    let Some((server, store, client)) = store().await else {
        return;
    };
    let mut bound_to = vec!["B"; 49];
    bound_to.push("A");
    let rows = bound_rows(&store, &bound_to, &["A", "B"]).await;
    let mut tap = ApiTap::start(server.url(), client).await;
    let requests = tap.requests_of(scan(&store, &rows, "A")).await;
    assert_eq!(requests, vec![MSG_GET; 2], "one binding and A's record");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_scan_with_no_match_reads_each_binding_once_in_parallel() {
    let Some((server, store, client)) = store().await else {
        return;
    };
    let bound_to: Vec<&str> = (0..200)
        .map(|index| if index % 2 == 0 { "B" } else { "C" })
        .collect();
    let rows = bound_rows(&store, &bound_to, &["B", "C"]).await;
    let mut tap = ApiTap::start(server.url(), client).await;
    let routed = tap.routed_by(scan(&store, &rows, "X")).await;
    let reads = routed
        .iter()
        .filter(|message| message.subject.as_str() == format!("$JS.API.{MSG_GET}"))
        .count();
    assert_eq!(reads, 201, "one read per binding and one for X's record");
    let most = most_reads_in_flight(&routed);
    assert!(most > 1, "reads ran one at a time");
}
