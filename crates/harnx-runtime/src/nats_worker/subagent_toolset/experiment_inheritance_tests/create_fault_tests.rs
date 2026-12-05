//! Exercise the metadata-create Err arm, not parent preparation or Ok(None) CAS collisions.
use super::*;

#[derive(Clone, Copy)]
enum CreateOutcome {
    Own,
    Foreign,
    Vacant,
}

struct CreateFault {
    creates: Arc<AtomicUsize>,
    fallback_errors: Arc<AtomicUsize>,
    committed: Arc<parking_lot::Mutex<Option<SessionMetadata>>>,
    _task: tokio_util::task::AbortOnDropHandle<()>,
}

impl CreateFault {
    async fn install(fixture: &mut Fixture, outcome: CreateOutcome) -> Result<Self> {
        let client = fixture.js.client().clone();
        let store = fixture.toolset.session_metadata.clone();
        let mut requests = client.subscribe("EXPERIMENT_CREATE.>".to_string()).await?;
        fixture.js.query_account().await?;
        let creates = Arc::new(AtomicUsize::new(0));
        let fallback_errors = Arc::new(AtomicUsize::new(0));
        let committed = Arc::new(parking_lot::Mutex::new(None));
        let (writes, errors, winner) =
            (creates.clone(), fallback_errors.clone(), committed.clone());
        let task = tokio_util::task::AbortOnDropHandle::new(tokio::spawn(async move {
            let mut fail_sdk_read = false;
            while let Some(request) = requests.next().await {
                let subject = request.subject.as_str();
                let write_key = subject.strip_prefix("EXPERIMENT_CREATE.WRITE.");
                let metadata_create = write_key.is_some_and(|key| key.ends_with("/meta"));
                let first_create = metadata_create && writes.fetch_add(1, Ordering::SeqCst) == 0;
                let response = if first_create {
                    let committed = commit_create_winner(&store, outcome, &request.payload).await;
                    *winner.lock() = committed;
                    // async-nats create reads after a publish error and otherwise
                    // translates a committed row to AlreadyExists/Ok(None). Fail
                    // that SDK fallback too, so SessionMetadataStore::create really
                    // returns Err and the reservation's own leader recheck decides.
                    fail_sdk_read = true;
                    json!({"error":{"code":400,"err_code":10003,"description":"injected metadata create ack failure"}}).to_string().into()
                } else if fail_sdk_read && subject.contains(".STREAM.MSG.GET.") {
                    fail_sdk_read = false;
                    errors.fetch_add(1, Ordering::SeqCst);
                    json!({"error":{"code":400,"err_code":10003,"description":"injected metadata create fallback failure"}}).to_string().into()
                } else {
                    forward_create_request(&client, &request).await
                };
                client
                    .publish(request.reply.expect("request reply"), response)
                    .await
                    .expect("proxy reply");
            }
        }));
        let proxy = jetstream::with_prefix(fixture.js.client().clone(), "EXPERIMENT_CREATE");
        let mut kv = fixture.toolset.session_metadata.kv_store().clone();
        kv.stream = proxy
            .get_stream(format!("KV_{SESSION_METADATA_BUCKET}"))
            .await?;
        kv.put_prefix = Some("EXPERIMENT_CREATE.WRITE.".into());
        kv.use_jetstream_prefix = false;
        fixture.toolset.session_metadata =
            SessionMetadataStore::from_store(kv, fixture.js.client().clone());
        Ok(Self {
            creates,
            fallback_errors,
            committed,
            _task: task,
        })
    }
}

async fn commit_create_winner(
    store: &SessionMetadataStore,
    outcome: CreateOutcome,
    payload: &[u8],
) -> Option<SessionMetadata> {
    let mut metadata: SessionMetadata = serde_json::from_slice(payload).expect("metadata write");
    match outcome {
        CreateOutcome::Own => {}
        CreateOutcome::Foreign => {
            metadata.creation_invocation = Some("foreign-invocation".into());
            let foreign = SessionMetadata::new(
                &metadata.session_id,
                SessionInitializer::named("metis", Default::default())
                    .with_experiment_state(assigned(ExperimentArm::Baseline))
                    .expect("foreign state"),
            );
            metadata.extensions = foreign.extensions;
        }
        CreateOutcome::Vacant => {}
    }
    if matches!(outcome, CreateOutcome::Vacant) {
        return None;
    }
    store
        .create(&metadata)
        .await
        .expect("commit race winner")
        .expect("fresh winner");
    Some(metadata)
}

async fn forward_create_request(
    client: &async_nats::Client,
    request: &async_nats::Message,
) -> bytes::Bytes {
    let subject = request.subject.as_str();
    let write_key = subject.strip_prefix("EXPERIMENT_CREATE.WRITE.");
    let target = if let Some(key) = write_key {
        format!("$KV.{SESSION_METADATA_BUCKET}.{key}")
    } else {
        subject.replacen("EXPERIMENT_CREATE", "$JS.API", 1)
    };
    let response = client
        .request_with_headers(
            target,
            request.headers.clone().unwrap_or_default(),
            request.payload.clone(),
        )
        .await
        .expect("forward broker request");
    if subject.contains(".STREAM.INFO.") {
        let mut info: Value = serde_json::from_slice(&response.payload).expect("stream info");
        // Only this handle's cached config changes. Force SDK
        // create's fallback onto the controllable leader API.
        info["config"]["allow_direct"] = json!(false);
        serde_json::to_vec(&info)
            .expect("cached stream config")
            .into()
    } else {
        response.payload
    }
}

async fn create_error_case(outcome: CreateOutcome) -> Result<()> {
    harnx_core::require_nextest();
    let mut fixture = Fixture::new().await?;
    let parent = fixture
        .parent(
            "create-error-parent",
            Some(assigned(ExperimentArm::Variant)),
        )
        .await?;
    let fault = CreateFault::install(&mut fixture, outcome).await?;
    let request = fixture.request("session_send", "create-error-call", &parent,
        json!({"message":"only our reservation may receive this prompt", "metadata":patch_json()})).await?;
    let context = fixture.context(&request).await?;
    let seconds = context
        .run_context
        .as_ref()
        .context("inherited context")?
        .started_at_ms
        / 1000;
    let first = crate::utils::session_name::encode_timestamp_session_id(seconds);
    let result = fixture.send(&request, context.clone()).await;
    assert_eq!(
        fault.fallback_errors.load(Ordering::SeqCst),
        1,
        "actual metadata-create Err must reach reservation recovery, not Ok(None)"
    );
    let first_key = harnx_core::session_identity::session_key(Some("metis"), &first);
    if matches!(outcome, CreateOutcome::Vacant) {
        return assert_vacant_create_failure(&fixture, &fault, &context, &first_key, result).await;
    }
    let sent = result?;
    let committed = fault.committed.lock().clone().context("committed winner")?;
    assert_eq!(
        fixture.record(&first).await?.metadata,
        committed,
        "recovery must retain winner exactly"
    );
    match outcome {
        CreateOutcome::Own => {
            assert_own_reservation(
                &fault,
                &context,
                &committed,
                &sent.handle.session_id,
                &first,
            );
        }
        CreateOutcome::Foreign => {
            assert_foreign_occupant(
                &fixture,
                &fault,
                &context,
                &committed,
                &sent.handle.session_id,
            )
            .await?;
        }
        CreateOutcome::Vacant => unreachable!(),
    }
    assert_dispatched_reservation(&fixture, &context, &sent.handle.session_id).await
}

fn assert_own_reservation(
    fault: &CreateFault,
    context: &ToolInvocationContext,
    committed: &SessionMetadata,
    sent_id: &str,
    first: &str,
) {
    assert_eq!(sent_id, first, "own committed reservation recovers");
    assert_eq!(
        fault.creates.load(Ordering::SeqCst),
        1,
        "own winner must not allocate again"
    );
    assert_eq!(
        committed.creation_invocation.as_deref(),
        Some(context.call_id.as_str())
    );
}

async fn assert_vacant_create_failure(
    fixture: &Fixture,
    fault: &CreateFault,
    context: &ToolInvocationContext,
    first_key: &str,
    result: Result<async_session::dispatch::DispatchedPrompt, ToolInvokeError>,
) -> Result<()> {
    let error = result
        .err()
        .context("vacant create failure must propagate")?;
    assert!(
        error
            .to_string()
            .contains("injected metadata create fallback failure"),
        "{error}"
    );
    assert_eq!(
        fault.creates.load(Ordering::SeqCst),
        1,
        "vacant failure must not allocate another ID"
    );
    assert!(fixture
        .toolset
        .session_metadata
        .get(first_key)
        .await?
        .is_none());
    assert!(fixture
        .toolset
        .session_metadata
        .admission(first_key, &context.call_id)
        .await?
        .is_none());
    assert_stream_absent(&fixture.js, first_key).await?;
    assert!(fault.committed.lock().is_none());
    Ok(())
}

async fn assert_foreign_occupant(
    fixture: &Fixture,
    fault: &CreateFault,
    context: &ToolInvocationContext,
    committed: &SessionMetadata,
    sent_id: &str,
) -> Result<()> {
    let seconds = crate::utils::session_name::decode_timestamp_session_id(&committed.session_id)
        .context("foreign winner must occupy a timestamp candidate")?;
    assert_eq!(
        sent_id,
        crate::utils::session_name::encode_timestamp_session_id(seconds + 1),
        "foreign occupant requires normal candidate retry"
    );
    assert_eq!(fault.creates.load(Ordering::SeqCst), 2);
    assert_eq!(
        committed.creation_invocation.as_deref(),
        Some("foreign-invocation")
    );
    assert_eq!(
        experiment_state(committed)?,
        Some(assigned(ExperimentArm::Baseline))
    );
    assert!(
        fixture
            .toolset
            .session_metadata
            .admission(&committed.storage_key(), &context.call_id)
            .await?
            .is_none(),
        "foreign winner must never receive admission"
    );
    assert_stream_absent(&fixture.js, &committed.storage_key()).await?;
    let events =
        crate::nats_session_log::NatsSessionLog::new(fixture.js.clone(), committed.storage_key())
            .load_events_latest_async()
            .await?;
    assert!(events.is_empty(), "foreign winner must receive no prompt");
    Ok(())
}

async fn assert_dispatched_reservation(
    fixture: &Fixture,
    context: &ToolInvocationContext,
    sent_id: &str,
) -> Result<()> {
    fixture
        .assert_initial(sent_id, &assigned(ExperimentArm::Variant))
        .await?;
    let admitted = fixture.record(sent_id).await?;
    assert_eq!(
        admitted.metadata.creation_invocation.as_deref(),
        Some(context.call_id.as_str())
    );
    assert!(
        fixture
            .toolset
            .session_metadata
            .admission(&admitted.metadata.storage_key(), &context.call_id)
            .await?
            .is_some(),
        "recovered own child is admitted"
    );
    let events = crate::nats_session_log::NatsSessionLog::new(
        fixture.js.clone(),
        admitted.metadata.storage_key(),
    )
    .load_events_latest_async()
    .await?;
    assert_eq!(events.iter().filter(|(_, entry)| matches!(entry, harnx_core::session::SessionLogEntry::Message { role, .. } if role.is_user())).count(), 1,
        "only our selected reservation receives exactly one prompt");
    Ok(())
}

#[tokio::test]
async fn nats_experiment_generated_create_error_recovers_own_committed_reservation() -> Result<()> {
    create_error_case(CreateOutcome::Own).await
}

#[tokio::test]
async fn nats_experiment_generated_create_error_retries_foreign_occupant_without_dispatch(
) -> Result<()> {
    create_error_case(CreateOutcome::Foreign).await
}

#[tokio::test]
async fn nats_experiment_generated_create_error_vacant_preserves_error_without_dispatch(
) -> Result<()> {
    create_error_case(CreateOutcome::Vacant).await
}
