//! A load reads long logs through a consumer. Loads through servers other
//! than the writer's must still return every entry the writer has had
//! acknowledged.

use anyhow::{Context, Result};
use async_nats::jetstream;
use harnx_core::{
    message::{MessageContent, MessageRole},
    require_nextest,
    session::SessionLogEntry,
};
use harnx_runtime::{
    nats_session_log::NatsSessionLog,
    nats_session_metadata::{SessionInitializer, SessionMetadata, SessionMetadataStore},
    session_log_layout::SessionLogLayout,
};

const ROUNDS: usize = 5;
const PER_ROUND: usize = 100;

fn entry(text: String) -> SessionLogEntry {
    SessionLogEntry::Message {
        id: None,
        role: MessageRole::User,
        content: MessageContent::Text(text),
        timestamp: None,
        fence_token: None,
    }
}

/// Appends go through server 0 and every load through another server, right
/// after the appends are acknowledged. Each load returns every acknowledged
/// entry, in order, however it was read.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn replicated_cohort_load_reads_its_own_writes() -> Result<()> {
    require_nextest();
    let Some(cluster) = harnx_test_bins::spawn_nats_cluster().await? else {
        return Ok(());
    };
    let replicas = cluster.len();
    let writer_js = jetstream::new(async_nats::connect(cluster[0].url()).await?);
    let metadata = SessionMetadata::new(
        uuid::Uuid::new_v4().to_string(),
        SessionInitializer::named("agent/replicated-load", Default::default())
            .with_log_layout(SessionLogLayout::Cohort)?,
    );
    SessionMetadataStore::ensure(&writer_js, replicas)
        .await?
        .create(&metadata)
        .await?
        .context("the session record is new")?;
    let key = metadata.storage_key();
    let writer = NatsSessionLog::new_with_replicas(writer_js, key.clone(), replicas);

    let mut readers = Vec::with_capacity(replicas - 1);
    for server in &cluster[1..] {
        let js = jetstream::new(async_nats::connect(server.url()).await?);
        readers.push(NatsSessionLog::new(js, key.clone()));
    }

    let mut expected = Vec::with_capacity(ROUNDS * PER_ROUND);
    for (round, reader) in (0..ROUNDS).zip(readers.iter().cycle()) {
        for i in 0..PER_ROUND {
            let appended = entry(format!("{round}-{i}"));
            let number = writer.append_event_async(&appended).await?;
            expected.push((number, appended));
        }
        let loaded = reader.load_events_async().await?;
        assert_eq!(
            loaded.len(),
            expected.len(),
            "round {round}: the load returned {} of {} entries",
            loaded.len(),
            expected.len()
        );
        assert_eq!(loaded, expected, "round {round}");
    }
    Ok(())
}
