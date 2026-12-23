use super::{fixture::*, *};

async fn pending(f: &Fixture) -> Result<(Scope, Snapshot, Budget)> {
    f.dispatch().await?;
    let budget = Budget::new(WaitLimit::Seconds(120), BudgetStops::default());
    let handle = PromptHandle {
        session_id: "child-1".into(),
        prompt_id: "original-prompt".into(),
    };
    let scope = match Scope::resolve(&f.toolset, &handle, &f.wait_context(), &budget).await {
        Ok(scope) => scope,
        Err(_) => anyhow::bail!("scope resolution"),
    };
    let mut snapshot = Snapshot::default();
    snapshot.refresh(&f.log, &scope, &budget).await.unwrap();
    assert_eq!(snapshot.status(), SessionPromptStatus::Pending);
    Ok((scope, snapshot, budget))
}

#[tokio::test]
async fn terminal_committed_after_snapshot_suppresses_repair_and_preserves_first_result(
) -> Result<()> {
    let f = Fixture::new().await?;
    let (scope, mut snapshot, budget) = pending(&f).await?;
    f.append(end(1)).await?;
    block(&f).await?;
    let result = super::super::repair::repair_once(&f.toolset, &scope, &mut snapshot, &budget)
        .await
        .unwrap();
    assert_eq!(result, None);
    assert_eq!(snapshot.status(), SessionPromptStatus::Completed);
    assert_eq!(snapshot.output_end(), 2);
    assert_eq!(f.activation_count().await?, 1);
    Ok(())
}

#[tokio::test]
async fn purged_original_after_cached_pending_snapshot_cannot_be_repaired() -> Result<()> {
    let f = Fixture::legacy().await?;
    let (scope, mut snapshot, budget) = pending(&f).await?;
    // Keep a tail row, so the incremental scanner cannot infer this purge from
    // a missing future sequence. Repair must revalidate the exact source row.
    f.append(fixture::message(
        "partial",
        harnx_core::message::MessageRole::Assistant,
        "partial",
    ))
    .await?;
    let stream =
        f.js.get_stream(crate::nats_session_log::stream_name_for_session(
            f.log.storage_key(),
        ))
        .await?;
    stream.delete_message(1).await?;
    let result =
        super::super::repair::repair_once(&f.toolset, &scope, &mut snapshot, &budget).await;
    assert_eq!(result, Err(Stop::Unavailable));
    assert_eq!(f.activation_count().await?, 1);
    Ok(())
}

/// A child session deleted while its parent waits, its log purged and its
/// location closed (the default, cohort layout), stops the wait: the cached
/// pending snapshot's next refresh reports the child unavailable rather
/// than still pending, repair does not reactivate it, and a fresh wait
/// fails instead of reporting it pending.
#[tokio::test]
async fn deleted_child_after_cached_pending_snapshot_is_unavailable() -> Result<()> {
    let f = Fixture::new().await?;
    let (scope, mut snapshot, budget) = pending(&f).await?;
    let store = crate::nats_session_metadata::SessionMetadataStore::ensure(&f.js, 1).await?;
    let record = store.get(f.log.storage_key()).await?.expect("child record");
    assert!(
        crate::nats_session_metadata::session_log_location(&record.metadata)?.is_some(),
        "the child must be a cohort session"
    );
    crate::nats_admin::delete_session_state(
        &f.js,
        None,
        f.log.storage_key(),
        crate::nats_admin::StreamDeletion::First,
    )
    .await?;
    assert_eq!(
        snapshot.refresh(&f.log, &scope, &budget).await,
        Err(Stop::Unavailable)
    );
    let repaired =
        super::super::repair::repair_once(&f.toolset, &scope, &mut snapshot, &budget).await;
    assert_eq!(repaired, Err(Stop::Unavailable));
    assert_eq!(f.activation_count().await?, 1);
    // The deletion removed the record that binds the prompt to the child.
    let waited = f.observe_once(json!({}), f.wait_context()).await;
    assert!(
        waited.is_err(),
        "a deleted child must not read as pending: {waited:?}"
    );
    Ok(())
}

/// A wait's deadline can land inside a later pass. That pass proves nothing,
/// so the wait still reports the status its last complete pass proved. A
/// broker failure is different: the state is not known any more.
#[tokio::test]
async fn deadline_inside_a_later_pass_keeps_the_last_complete_observation() -> Result<()> {
    let f = Fixture::new().await?;
    let (scope, mut snapshot, budget) = pending(&f).await?;
    let handle = PromptHandle {
        session_id: "child-1".into(),
        prompt_id: "original-prompt".into(),
    };
    let spent =
        || Budget::snapshot_with_pass_limit(CancellationToken::new(), std::time::Duration::ZERO);
    for (stop, status, complete) in [
        (Stop::Expired, "pending", true),
        (Stop::CallerDeadline, "pending", true),
        (Stop::Unavailable, "unknown", false),
    ] {
        snapshot.refresh(&f.log, &scope, &budget).await.unwrap();
        let mut frame = Frame::new(&handle, RESULT_MAX_BYTES);
        frame.update(&snapshot);
        assert_eq!(
            snapshot.refresh(&f.log, &scope, &spent()).await,
            Err(Stop::Expired)
        );
        frame.update(&snapshot);
        frame.stopped(stop);
        let result = frame.finish(&budget);
        assert_eq!(result["status"], status, "{stop:?}: {result}");
        assert_eq!(result["observation"]["complete"], complete, "{stop:?}");
    }

    // An unprovable state keeps its reason the same way.
    f.append(harnx_core::session::SessionLogEntry::Rewind { after_seq: 0 })
        .await?;
    snapshot.refresh(&f.log, &scope, &budget).await.unwrap();
    let mut frame = Frame::new(&handle, RESULT_MAX_BYTES);
    frame.update(&snapshot);
    assert_eq!(
        snapshot.refresh(&f.log, &scope, &spent()).await,
        Err(Stop::Expired)
    );
    frame.update(&snapshot);
    frame.stopped(Stop::Expired);
    assert_unprovable(&frame.finish(&budget), true);

    // Without a complete pass there is no status to keep.
    let mut unread = Snapshot::default();
    let mut frame = Frame::new(&handle, RESULT_MAX_BYTES);
    assert_eq!(
        unread.refresh(&f.log, &scope, &spent()).await,
        Err(Stop::Expired)
    );
    frame.update(&unread);
    frame.stopped(Stop::Expired);
    assert_eq!(frame.finish(&budget)["status"], "unknown");
    Ok(())
}
