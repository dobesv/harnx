//! Public serve-style legacy decisions must use pinned observer reads, not full history.
use super::*;

async fn decide_pending_and_retry(approved: bool) -> Result<()> {
    let mut fixture = Fixture::new().await?;
    fixture.source = fixture.source.with_observer_reads_pinned(None).await?;
    let reference = fixture.reference().await?;
    let mut commands = fixture
        .client
        .subscribe(control_subject(fixture.source.storage_key()))
        .await?;
    async_nats::jetstream::new(fixture.client.clone())
        .query_account()
        .await?;

    let apply = async {
        let message = commands.next().await.context("worker control request")?;
        assert_eq!(
            ControlCommand::from_bytes(&message.payload)?,
            ControlCommand::HitlApprovalDecision {
                tool_call_id: CALL.into(),
                approved,
                note: Some("original note".into()),
                request_seq: Some(reference.request_seq),
            }
        );
        assert!(message.reply.is_some());
        // Commit through the lease-fenced worker sink, but lose the acknowledgement.
        fixture
            .commit_decision_with_note(approved, Some("original note".into()))
            .await
    };
    let decide = fixture
        .source
        .decide_hitl_approval(CALL, approved, Some("original note".into()));
    let (_, applied) = tokio::time::timeout(Duration::from_secs(30), async {
        tokio::try_join!(apply, decide)
    })
    .await??;
    assert!(
        applied,
        "pending legacy approval must observe the durable commit"
    );
    fixture.assert_single_decision().await?;
    let decided = fixture.backend.load_events_latest_async().await?;
    assert!(matches!(
        &decided.last().context("durable decision")?.1,
        SessionLogEntry::HitlApprovalDecision { tool_call_id, approved: answer, note, .. }
            if tool_call_id == CALL && *answer == approved && note.as_deref() == Some("original note")
    ));

    // No request remains pending: these calls must select latest_request instead.
    assert!(
        fixture
            .source
            .decide_hitl_approval(CALL, approved, Some("retry note".into()))
            .await?
    );
    assert!(
        !fixture
            .source
            .decide_hitl_approval(CALL, !approved, None)
            .await?
    );
    assert_eq!(fixture.backend.load_events_latest_async().await?, decided);

    fixture.complete_round().await?;
    let completed = fixture.backend.load_events_latest_async().await?;
    assert!(
        fixture
            .source
            .decide_hitl_approval(CALL, approved, Some("completed retry".into()))
            .await?
    );
    assert!(
        !fixture
            .source
            .decide_hitl_approval(CALL, !approved, None)
            .await?
    );
    assert_eq!(fixture.backend.load_events_latest_async().await?, completed);
    fixture.assert_single_decision().await?;
    fixture.lease.release().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_observed_legacy_hitl_approval_recovers_commit_and_retries_idempotently() -> Result<()>
{
    decide_pending_and_retry(true).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_observed_legacy_hitl_denial_recovers_commit_and_retries_idempotently() -> Result<()> {
    decide_pending_and_retry(false).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_observed_legacy_hitl_missing_request_does_not_write() -> Result<()> {
    let mut fixture = Fixture::new().await?;
    fixture.source = fixture.source.with_observer_reads_pinned(None).await?;
    fixture.complete_round().await?;
    fixture
        .backend
        .append_event(&SessionLogEntry::ToolCalls {
            text: "no approval requested".into(),
            thought: None,
            calls: vec![ToolCall::new(
                "read".into(),
                json!({}),
                Some("no-request".into()),
                None,
            )],
            timestamp: None,
            fence_token: Some(fixture.lease.fence_token()),
        })
        .await?;
    let before = fixture.backend.load_events_latest_async().await?;
    for tool in ["no-request", "unknown-call"] {
        for approved in [true, false] {
            assert!(
                !fixture
                    .source
                    .decide_hitl_approval(tool, approved, None)
                    .await?
            );
        }
    }
    assert_eq!(fixture.backend.load_events_latest_async().await?, before);
    fixture.lease.release().await?;
    Ok(())
}
