use super::{cohort, new_message_id, NatsSessionLog, READ_TIMEOUT};
use anyhow::{Context, Result};
use async_nats::header::NATS_MESSAGE_ID;
use async_nats::jetstream::stream::LastRawMessageErrorKind;
use harnx_core::session::SessionLogEntry;
use tokio::time::timeout;

/// An id-less retained prompt needs its exact durable sequence for subsequent
/// compactions. A payload match could mistake another writer's prompt for ours.
pub(super) async fn confirm_legacy_prompt(
    log: &NatsSessionLog,
    entry: &SessionLogEntry,
    expected_tail: u64,
    message_id: &str,
) -> Result<Option<u64>> {
    if !matches!(entry, SessionLogEntry::Message { id: None, role, .. } if role.is_user()) {
        return Ok(None);
    }
    let Some(seq) = expected_tail.checked_add(1) else {
        return Ok(None);
    };
    let reader = NatsSessionLog::new(log.jetstream.clone(), log.session_id.clone());
    Ok(has_publish_id(&reader, seq, message_id)
        .await?
        .then_some(seq))
}

/// A marker acknowledgement can be lost after JetStream has committed it.
/// Recover by matching this publish's ID at its only possible sequence.
pub(crate) async fn append_compaction_marker(
    log: &NatsSessionLog,
    entry: &SessionLogEntry,
    expected_tail: u64,
) -> Result<u64> {
    let message_id = new_message_id();
    let error = match log
        .try_append_fenced(entry, expected_tail, &message_id)
        .await
    {
        Ok(Some(seq)) => return Ok(seq),
        Ok(None) => anyhow::anyhow!("session log changed while preparing compaction"),
        Err(error) => error,
    };
    // A retry can return a sequence conflict after the first publish landed.
    confirm_marker(log, expected_tail, &message_id, error).await
}

async fn confirm_marker(
    log: &NatsSessionLog,
    expected_tail: u64,
    message_id: &str,
    error: anyhow::Error,
) -> Result<u64> {
    let seq = expected_tail
        .checked_add(1)
        .context("no sequence for compaction marker")?;
    match has_publish_id(log, seq, message_id).await {
        Ok(true) => Ok(seq),
        Ok(false) => Err(error),
        Err(read_error) => Err(error.context(format!(
            "could not confirm the compaction marker: {read_error:#}"
        ))),
    }
}

async fn has_publish_id(log: &NatsSessionLog, seq: u64, message_id: &str) -> Result<bool> {
    log.read_by_layout(
        log.optional_read(),
        |stream| async move {
            let Some(stream) = stream else {
                return Ok(false);
            };
            let raw = match timeout(READ_TIMEOUT, stream.get_raw_message(seq)).await? {
                Ok(raw) => raw,
                Err(error) if error.kind() == LastRawMessageErrorKind::NoMessageFound => {
                    return Ok(false)
                }
                Err(error) => return Err(error.into()),
            };
            Ok(raw.sequence == seq
                && raw
                    .headers
                    .get(NATS_MESSAGE_ID)
                    .is_some_and(|id| id.as_str() == message_id))
        },
        |loc| async move {
            let Some(entry) = cohort::entry(&log.jetstream, &loc, seq).await? else {
                return Ok(cohort::tail(&log.jetstream, &loc).await?.map(|_| false));
            };
            let id = loc.message_id(&log.session_id, message_id);
            Ok(Some(entry.message_id.as_deref() == Some(id.as_str())))
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::{confirm_marker, NatsSessionLog, SessionLogEntry};
    use crate::nats_session_log::cohort_test_support::{broker, cohort_log, new_id, AGENT};
    use crate::nats_session_log::{is_sequence_conflict, FencedAppend};
    use harnx_core::message::{MessageContent, MessageRole};

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn retained_legacy_prompt_recovers_its_sequence_after_a_lost_ack() {
        let Some((_server, js)) = broker().await else {
            return;
        };
        let log = NatsSessionLog::for_agent(js, AGENT, &new_id()).with_replicas(1);
        let prompt = SessionLogEntry::Message {
            id: None,
            role: MessageRole::User,
            content: MessageContent::Text("historical prompt".to_string()),
            timestamp: None,
            fence_token: None,
        };
        log.append_event_with_message_id_async(&prompt, "retained")
            .await
            .unwrap();
        log.append_event_with_message_id_async(&prompt, "different")
            .await
            .unwrap();

        let refusal = log
            .append_event_with_expected_last_sequence_and_message_id_async(&prompt, 0, "retained")
            .await
            .unwrap_err();
        assert!(is_sequence_conflict(&refusal), "{refusal:#}");
        assert!(matches!(
            log.append_fenced(&prompt, 0, "retained").await.unwrap(),
            FencedAppend::Appended(1)
        ));
        assert!(matches!(
            log.append_fenced(&prompt, 0, "different").await.unwrap(),
            FencedAppend::Conflict { .. }
        ));
        assert_eq!(log.load_events_async().await.unwrap().len(), 2);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn compaction_recovers_only_its_own_marker_after_a_lost_ack() {
        let Some((_server, js)) = broker().await else {
            return;
        };
        let legacy = NatsSessionLog::for_agent(js.clone(), AGENT, &new_id()).with_replicas(1);
        let cohort = cohort_log(&js, AGENT, &new_id()).await;
        let marker = SessionLogEntry::Compress {
            prompt: "same summary".into(),
        };
        for log in [legacy, cohort] {
            assert_eq!(
                log.append_event_with_message_id_async(&marker, "own-marker")
                    .await
                    .unwrap(),
                1
            );
            assert_eq!(
                log.append_event_with_message_id_async(&marker, "newer-marker")
                    .await
                    .unwrap(),
                2
            );
            let lost_ack = || anyhow::anyhow!("publish acknowledgement lost");
            assert_eq!(
                confirm_marker(&log, 0, "own-marker", lost_ack())
                    .await
                    .unwrap(),
                1
            );
            assert!(confirm_marker(&log, 0, "newer-marker", lost_ack())
                .await
                .is_err());
        }
    }
}
