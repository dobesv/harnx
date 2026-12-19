use super::*;
use harnx_core::message::MessageRole;

#[tokio::test]
async fn mid_array_source_loss_aborts_body_without_snapshot_or_success_terminal() -> Result<()> {
    let entries = vec![
        message(Some("large"), MessageRole::User, &"x".repeat(100_000)),
        message(
            Some("lost"),
            MessageRole::Assistant,
            "must not disappear silently",
        ),
    ];
    let mut fixture = Fixture::legacy(&entries).await?;
    let source = fixture.source(false).await?;
    // Lost after discovery, before the body reads it. A loss after the body
    // has started can go unseen: the reader reads ahead, and an entry it
    // already holds is still the cut's.
    fixture.delete(2).await?;
    let output = source.stream(
        SnapshotFeatures::WITH_HISTORY_REASONING,
        Some(Arc::new(std::sync::Mutex::new(
            crate::ag_ui_lifecycle::LiveStreamGuard::default(),
        ))),
        OutputBudget {
            chunk_bytes: 13,
            queue_slots: 1,
        },
    );
    let terminal = futures_util::stream::once(async {
        Ok(OutputChunk::complete(
            Bytes::from_static(b"data: {\"type\":\"RUN_FINISHED\"}\n\n"),
            true,
        ))
    });
    let mut response = response(Box::pin(output.chain(terminal)));
    let mut parser = SnapshotParser::default();
    while !parser
        .pending
        .windows(20)
        .any(|part| part == b"xxxxxxxxxxxxxxxxxxxx")
    {
        parser.push(
            &response
                .body_mut()
                .frame()
                .await
                .unwrap()?
                .into_data()
                .unwrap(),
        );
    }
    let mut failed = false;
    while let Some(frame) = response.body_mut().frame().await {
        match frame {
            Ok(frame) => parser.push(&frame.into_data().unwrap()),
            Err(error) => {
                assert!(error.to_string().contains("missing"), "{error}");
                failed = true;
                break;
            }
        }
    }
    assert!(failed);
    assert!(parser
        .events
        .iter()
        .all(|event| event["type"] != "MESSAGES_SNAPSHOT"
            && event["type"] != "RUN_FINISHED"
            && event["type"] != "RUN_ERROR"));
    assert!(response.body_mut().frame().await.is_none());
    Ok(())
}

/// Prepare a source and return its HTTP response, whose body starts only
/// when the returned sender fires.
async fn response_before_first_poll(
    fixture: &mut Fixture,
) -> Result<(tokio::sync::oneshot::Sender<()>, crate::AppResponse)> {
    let source = fixture.source(false).await?;
    // Block producer start until after returning the actual HTTP response.
    let (start, ready) = tokio::sync::oneshot::channel();
    let output = sse_output::produce(OutputBudget::default(), move |writer| async move {
        ready.await.map_err(std::io::Error::other)?;
        source.preflight().await.map_err(std::io::Error::other)?;
        source
            .write(&writer, SnapshotFeatures::default(), None)
            .await
            .map_err(std::io::Error::other)
    });
    let response = response(output);
    assert_eq!(response.status(), http::StatusCode::OK);
    Ok((start, response))
}

#[tokio::test]
async fn source_loss_after_response_return_before_first_poll_is_body_failure() -> Result<()> {
    let entries = vec![message(Some("one"), MessageRole::User, "prompt")];
    let mut fixture = Fixture::legacy(&entries).await?;
    let (start, mut response) = response_before_first_poll(&mut fixture).await?;
    fixture.js.delete_stream(&fixture.stream_name).await?;
    start.send(()).unwrap();
    assert!(response.body_mut().frame().await.unwrap().is_err());
    assert!(response.body_mut().frame().await.is_none());
    Ok(())
}

/// The log of a cohort session lives in a stream other sessions share, so
/// it is lost by deleting the session, which closes the record's location,
/// purges the log's entries and removes the record.
#[tokio::test]
async fn cohort_source_loss_after_response_return_is_body_failure() -> Result<()> {
    let entries = vec![message(Some("one"), MessageRole::User, "prompt")];
    let mut fixture = Fixture::new(&entries).await?;
    let key = fixture.log.storage_key().to_owned();
    assert!(
        crate::test_support::recorded_log_location(&fixture.js, &key)
            .await?
            .is_some(),
        "the default session must be a cohort session"
    );
    let (start, mut response) = response_before_first_poll(&mut fixture).await?;
    fixture.delete_session().await?;
    start.send(()).unwrap();
    assert!(response.body_mut().frame().await.unwrap().is_err());
    assert!(response.body_mut().frame().await.is_none());
    Ok(())
}

#[tokio::test]
async fn pre_response_preflight_failure_and_pre_event_fallback_keep_existing_cut() -> Result<()> {
    let entries = vec![message(
        Some("one"),
        MessageRole::User,
        "old validated snapshot",
    )];
    let mut fixture = Fixture::legacy(&entries).await?;
    let previous = fixture.source(false).await?;
    fixture
        .log
        .append_event_async(&message(
            Some("new"),
            MessageRole::User,
            "newer tail must not enter fallback",
        ))
        .await?;
    let fallback = SnapshotSource::refresh_or_fallback(
        Err(anyhow::anyhow!("refresh failed before event start")),
        &previous,
        1,
    )
    .await?;
    assert_eq!(fallback.projection().replay().cut().upper_sequence(), 1);
    let mut actual =
        events(fallback.stream(SnapshotFeatures::default(), None, OutputBudget::default())).await?;
    let mut expected: Vec<Value> =
        HistorySnapshot::from_entries(&raw(&entries), &Default::default(), false)?
            .events_for(SnapshotFeatures::default())
            .into_iter()
            .map(|event| serde_json::to_value(event).unwrap())
            .collect();
    normalize_ids(&mut actual);
    normalize_ids(&mut expected);
    assert_eq!(actual, expected);
    fixture.delete(1).await?;
    assert!(
        SnapshotSource::refresh_or_fallback(Err(anyhow::anyhow!("refresh failed")), &previous, 1)
            .await
            .is_err(),
        "unavailable old cut takes completion-only failure branch, not partial success"
    );
    fixture.js.delete_stream(&fixture.stream_name).await?;
    assert!(
        previous.preflight().await.is_err(),
        "failure before response construction remains an ordinary request error"
    );
    Ok(())
}

#[tokio::test]
async fn preflight_rejects_hidden_raw_unknown_before_http_response() -> Result<()> {
    let mut fixture = Fixture::new(&[
        SessionLogEntry::Unknown,
        SessionLogEntry::Compress {
            prompt: "summary".into(),
        },
        message(Some("visible"), MessageRole::User, "visible"),
    ])
    .await?;
    let error = match fixture.source(false).await {
        Ok(_) => anyhow::bail!("raw Unknown was accepted"),
        Err(error) => error,
    };
    assert!(
        error.to_string().contains("unsupported or legacy"),
        "{error}"
    );
    Ok(())
}

#[tokio::test]
async fn advisory_prefix_refresh_and_fallback_exclude_advanced_tail() -> Result<()> {
    let entries = crate::transcript_snapshot::tests::fixture(23);
    let mut fixture =
        Fixture::legacy(&entries.iter().map(|(_, e)| e.clone()).collect::<Vec<_>>()).await?;
    let latest = fixture.source(false).await?;
    let cut = fixture.observer.capture_cut_through(6).await?;
    assert_eq!((cut.upper_sequence(), cut.retained_tail()), (6, 6));
    let candidate =
        SnapshotSource::prepare(Arc::new(ReplayPlan::discover(cut).await?), false, false).await?;
    let source = SnapshotSource::refresh_or_fallback(Ok(candidate), &latest, 6).await?;
    assert_eq!(source.projection().replay().cut().upper_sequence(), 6);
    let features = SnapshotFeatures::WITH_HISTORY_REASONING;
    let mut actual = events(source.stream(features, None, OutputBudget::default())).await?;
    let mut expected: Vec<_> =
        HistorySnapshot::from_entries(&entries[..6], &Default::default(), false)?
            .events_for(features)
            .into_iter()
            .map(|event| serde_json::to_value(event).unwrap())
            .collect();
    normalize_ids(&mut actual);
    normalize_ids(&mut expected);
    assert_eq!(actual, expected);
    // An uncapped candidate is never allowed to replace the advisory prefix.
    // Even when the previous successful source was newer, fallback truncates
    // under that same identity, not under a newly observed tail.
    let fallback = SnapshotSource::refresh_or_fallback(Ok(latest.clone()), &latest, 6).await?;
    assert_eq!(fallback.projection().replay().cut().upper_sequence(), 6);
    let mut actual = events(fallback.stream(features, None, OutputBudget::default())).await?;
    normalize_ids(&mut actual);
    assert_eq!(actual, expected);
    fixture.delete(6).await?;
    assert!(SnapshotSource::refresh_or_fallback(
        Err(anyhow::anyhow!("refresh failed")),
        &latest,
        6
    )
    .await
    .is_err());
    let cut = fixture.observer.capture_cut_through(6).await?;
    assert_eq!((cut.upper_sequence(), cut.retained_tail()), (6, 5));
    let empty = fixture.observer.capture_cut_through(0).await?;
    assert_eq!((empty.upper_sequence(), empty.retained_tail()), (0, 0));
    Ok(())
}

#[tokio::test]
async fn candidate_preflight_failure_selects_previous_validated_source_before_event() -> Result<()>
{
    let mut fixture = Fixture::legacy(&[message(Some("old"), MessageRole::User, "old")]).await?;
    let previous = fixture.source(false).await?;
    fixture
        .log
        .append_event_async(&SessionLogEntry::Compress {
            prompt: "new summary".into(),
        })
        .await?;
    let candidate = fixture.source(false).await?;
    fixture.delete(2).await?;
    let fallback = SnapshotSource::refresh_or_fallback(Ok(candidate), &previous, 2).await?;
    assert_eq!(fallback.projection().replay().cut().upper_sequence(), 1);
    assert_eq!(
        events(fallback.stream(SnapshotFeatures::default(), None, OutputBudget::default())).await?,
        events(previous.stream(SnapshotFeatures::default(), None, OutputBudget::default())).await?
    );
    Ok(())
}
