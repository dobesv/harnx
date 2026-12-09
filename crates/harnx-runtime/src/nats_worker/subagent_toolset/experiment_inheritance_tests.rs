//! Trusted create-only cohort inheritance. All broker cases require NATS.
mod create_fault_tests;
use super::child_metadata_tests::{
    broker_toolset, journal_tool_request, journaled_invocation_context, patch_json,
    ToolJournalIdentity,
};
use super::*;
use crate::nats_session_metadata::{
    experiment_state, metadata_key, ExperimentArm, ExperimentState, SessionInitializer,
    SessionMetadata, SessionMetadataStore, SESSION_METADATA_BUCKET,
};
use anyhow::{Context, Result};
use futures_util::StreamExt;
use harnx_toolset_server::invocation_journal::InvocationJournal;
use serde_json::json;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

fn assigned(arm: ExperimentArm) -> ExperimentState {
    ExperimentState::Assigned {
        label: "family".into(),
        arm,
    }
}

fn remove_experiment(metadata: &mut SessionMetadata) {
    metadata
        .extensions
        .get_mut(crate::nats_session_metadata::SESSION_PROPERTIES_NAMESPACE)
        .expect("properties")
        .as_object_mut()
        .expect("map")
        .remove(crate::nats_session_metadata::EXPERIMENT_PROPERTY);
}

struct Fixture {
    server: crate::nats_test_common::NatsServerHandle,
    js: jetstream::Context,
    toolset: SubagentToolset,
    journal: InvocationJournal,
}

impl Fixture {
    async fn new() -> Result<Self> {
        let (server, js, toolset) = broker_toolset("metis", "local").await?;
        let journal = InvocationJournal::ensure(&js, 1).await?;
        Ok(Self {
            server,
            js,
            toolset,
            journal,
        })
    }

    async fn parent(&self, id: &str, state: Option<ExperimentState>) -> Result<String> {
        let mut initializer = SessionInitializer::named("parent", Default::default());
        initializer.properties = Default::default();
        let legacy = state.is_none();
        if let Some(state) = state {
            initializer = initializer.with_experiment_state(state)?;
        }
        let mut metadata = SessionMetadata::new(id, initializer);
        if legacy {
            remove_experiment(&mut metadata);
        }
        let key = metadata.storage_key();
        self.toolset
            .session_metadata
            .create(&metadata)
            .await?
            .context("fresh parent")?;
        Ok(key)
    }

    async fn request(
        &self,
        tool: &str,
        call: &str,
        parent: &str,
        args: Value,
    ) -> Result<harnx_toolset::ToolRequest> {
        journal_tool_request(
            &self.journal,
            call,
            ToolJournalIdentity {
                tool,
                agent: "metis",
                parent,
            },
            args,
        )
        .await
    }

    async fn context(&self, request: &harnx_toolset::ToolRequest) -> Result<ToolInvocationContext> {
        journaled_invocation_context(&self.journal, request).await
    }

    async fn send(
        &self,
        request: &harnx_toolset::ToolRequest,
        context: ToolInvocationContext,
    ) -> Result<async_session::dispatch::DispatchedPrompt, ToolInvokeError> {
        async_session::dispatch::dispatch_send(
            &self.toolset,
            request.args.clone(),
            CancellationToken::new(),
            context,
        )
        .await
        .map(|(sent, _)| sent)
    }

    async fn record(&self, id: &str) -> Result<crate::nats_session_metadata::MetadataRecord> {
        let key = harnx_core::session_identity::session_key(Some("metis"), id);
        self.toolset
            .session_metadata
            .get(&key)
            .await?
            .context("child exists")
    }

    /// Every live key in the session metadata bucket.
    async fn metadata_keys(&self) -> Result<std::collections::BTreeSet<String>> {
        let mut keys = self.toolset.session_metadata.kv_store().keys().await?;
        let mut all = std::collections::BTreeSet::new();
        while let Some(key) = keys.next().await {
            all.insert(key?);
        }
        Ok(all)
    }

    async fn invoke_public(
        &self,
        request: &harnx_toolset::ToolRequest,
        context: ToolInvocationContext,
    ) -> Result<Value, ToolInvokeError> {
        Toolset::invoke_with_context(
            &self.toolset,
            ToolInvocation {
                tool: request.tool.clone(),
                args: request.args.clone(),
                cancel: CancellationToken::new(),
                context,
            },
        )
        .await
    }

    async fn invoke_sync(
        &self,
        request: &harnx_toolset::ToolRequest,
        context: ToolInvocationContext,
    ) -> Result<Value> {
        if request.tool == "session_new" {
            Ok(self
                .toolset
                .session_new(request.args.clone(), CancellationToken::new(), context)
                .await?)
        } else {
            Ok(self
                .toolset
                .session_prompt(request.args.clone(), CancellationToken::new(), context)
                .await?)
        }
    }

    async fn assert_initial(&self, id: &str, expected: &ExperimentState) -> Result<()> {
        let record = self.record(id).await?;
        assert_eq!(experiment_state(&record.metadata)?, Some(expected.clone()));
        // Each key's first write is CAS revision zero. Global KV sequence can
        // exceed one because parents, journal and admission keys already exist.
        let raw = self
            .toolset
            .session_metadata
            .kv_store()
            .stream
            .get_raw_message(record.revision)
            .await?;
        assert_eq!(
            raw.headers
                .get("Nats-Expected-Last-Subject-Sequence")
                .map(|v| v.as_str()),
            Some("0"),
            "state must be in first metadata write, not a later patch"
        );
        Ok(())
    }
}

/// A real JetStream API proxy makes only the selected parent's metadata read
/// unavailable. Other keys use the same broker normally, including reservation
/// lookups. Gate permits deterministic create/failure races without sleeps.
struct ParentReads {
    calls: Arc<AtomicUsize>,
    fail: Arc<AtomicBool>,
    entered: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
    hold: Arc<AtomicBool>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for ParentReads {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl ParentReads {
    async fn install(fixture: &mut Fixture, parent: &str) -> Result<Self> {
        let client = fixture.js.client().clone();
        let mut requests = client.subscribe("EXPERIMENT_TEST.>".to_string()).await?;
        fixture.js.query_account().await?;
        let calls = Arc::new(AtomicUsize::new(0));
        let fail = Arc::new(AtomicBool::new(false));
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let hold = Arc::new(AtomicBool::new(false));
        let parent_subject = format!("$KV.{SESSION_METADATA_BUCKET}.{}", metadata_key(parent));
        let (count, failing, reached, resume, holding) = (
            calls.clone(),
            fail.clone(),
            entered.clone(),
            release.clone(),
            hold.clone(),
        );
        let task = tokio::spawn(async move {
            while let Some(request) = requests.next().await {
                let subject = request
                    .subject
                    .as_str()
                    .replacen("EXPERIMENT_TEST", "$JS.API", 1);
                let body: Value = serde_json::from_slice(&request.payload).unwrap_or_default();
                let is_parent = body["last_by_subj"] == parent_subject;
                if is_parent {
                    count.fetch_add(1, Ordering::SeqCst);
                    reached.notify_one();
                    if holding.load(Ordering::SeqCst) {
                        resume.notified().await;
                    }
                }
                let response = if is_parent && failing.load(Ordering::SeqCst) {
                    json!({"error":{"code":500,"err_code":10059,"description":"parent store unavailable"}}).to_string().into()
                } else {
                    client
                        .request(subject, request.payload)
                        .await
                        .expect("forward API request")
                        .payload
                };
                if let Some(reply) = request.reply {
                    client
                        .publish(reply, response)
                        .await
                        .expect("proxy response");
                }
            }
        });
        let proxy = jetstream::with_prefix(fixture.js.client().clone(), "EXPERIMENT_TEST");
        let mut kv = fixture.toolset.session_metadata.kv_store().clone();
        kv.stream = proxy
            .get_stream(format!("KV_{SESSION_METADATA_BUCKET}"))
            .await?;
        fixture.toolset.session_metadata =
            SessionMetadataStore::from_store(kv, fixture.js.client().clone());
        Ok(Self {
            calls,
            fail,
            entered,
            release,
            hold,
            task,
        })
    }

    fn unavailable(&self) {
        self.fail.store(true, Ordering::SeqCst);
    }
    fn pause(&self) {
        self.hold.store(true, Ordering::SeqCst);
    }
    async fn reached(&self) -> Result<()> {
        tokio::time::timeout(Duration::from_secs(30), self.entered.notified())
            .await
            .context("parent read never reached")?;
        Ok(())
    }
}

#[tokio::test]
async fn nats_experiment_send_inherits_all_parent_states_in_initial_record() -> Result<()> {
    let fixture = Fixture::new().await?;
    for (index, state) in [
        None,
        Some(ExperimentState::Pending),
        Some(ExperimentState::None),
        Some(assigned(ExperimentArm::Baseline)),
        Some(assigned(ExperimentArm::Variant)),
    ]
    .into_iter()
    .enumerate()
    {
        let parent = fixture
            .parent(&format!("parent-{index}"), state.clone())
            .await?;
        let expected = match state {
            Some(state @ ExperimentState::Assigned { .. }) => state,
            _ => ExperimentState::None,
        };
        for generated in [false, true] {
            let call = format!("send-{index}-{generated}");
            let mut args = json!({"message":"work", "metadata":patch_json()});
            if !generated {
                args["session_id"] = json!(format!("child-{index}"));
            }
            let request = fixture
                .request("session_send", &call, &parent, args)
                .await?;
            let sent = fixture
                .send(&request, fixture.context(&request).await?)
                .await?;
            fixture
                .assert_initial(&sent.handle.session_id, &expected)
                .await?;
        }
    }
    let request = fixture
        .request(
            "session_send",
            "absent-parent",
            "missing-parent",
            json!({"message":"work"}),
        )
        .await?;
    let sent = fixture
        .send(&request, fixture.context(&request).await?)
        .await?;
    fixture
        .assert_initial(&sent.handle.session_id, &ExperimentState::None)
        .await?;
    Ok(())
}

#[tokio::test]
async fn nats_experiment_generated_inheritance_one_read_preserves_patch_precedence_and_explicit_scope(
) -> Result<()> {
    let mut fixture = Fixture::new().await?;
    // Use existing metadata patch validation for ordinary custom properties.
    let mut initializer = SessionInitializer::named("parent", Default::default())
        .with_user_id("parent-user")
        .with_experiment_state(assigned(ExperimentArm::Variant))?;
    let parent_patch = child_metadata::extract(Some(serde_json::from_value(json!({"properties":{"set":[{"name":"customer","value":"parent","inherit":true},{"name":"parent_only","value":"inherited","inherit":true}]}}))?))?.context("patch")?;
    crate::nats_session_metadata::apply_to_initializer(&mut initializer, &parent_patch)?;
    let metadata = SessionMetadata::new("properties", initializer);
    let parent = metadata.storage_key();
    fixture.toolset.session_metadata.create(&metadata).await?;
    let reads = ParentReads::install(&mut fixture, &parent).await?;
    for generated in [true, false] {
        let mut args = json!({"message":"work", "metadata":patch_json()});
        if !generated {
            args["session_id"] = json!("explicit");
        }
        let request = fixture
            .request("session_send", &format!("scope-{generated}"), &parent, args)
            .await?;
        let sent = fixture
            .send(&request, fixture.context(&request).await?)
            .await?;
        let record = fixture.record(&sent.handle.session_id).await?;
        let properties = crate::nats_session_metadata::session_properties(&record.metadata)?;
        assert_eq!(
            properties.get("customer").context("child patch")?.value,
            "acme"
        );
        assert_eq!(properties.get("parent_only").is_some(), generated);
        assert_eq!(properties.get("user_id").is_some(), generated);
        fixture
            .assert_initial(&sent.handle.session_id, &assigned(ExperimentArm::Variant))
            .await?;
    }
    assert_eq!(
        reads.calls.load(Ordering::SeqCst),
        2,
        "one parent read per actual new child"
    );
    Ok(())
}

#[tokio::test]
async fn nats_experiment_generated_send_retry_without_checkpoint_and_existing_explicit_skip_unavailable_parent(
) -> Result<()> {
    let mut fixture = Fixture::new().await?;
    let parent = fixture
        .parent("retry", Some(assigned(ExperimentArm::Baseline)))
        .await?;
    let reads = ParentReads::install(&mut fixture, &parent).await?;
    for generated in [true, false] {
        let mut args = json!({"message":"work", "metadata":patch_json()});
        if !generated {
            args["session_id"] = json!("explicit-retry");
        }
        let request = fixture
            .request("session_send", &format!("retry-{generated}"), &parent, args)
            .await?;
        let sent = fixture
            .send(&request, fixture.context(&request).await?)
            .await?;
        let before = fixture.record(&sent.handle.session_id).await?;
        let calls = reads.calls.load(Ordering::SeqCst);
        reads.unavailable();
        let mut retry = fixture.context(&request).await?;
        retry.checkpoint = None;
        let again = fixture.send(&request, retry).await?;
        assert_eq!(again.handle, sent.handle);
        assert_eq!(
            fixture.record(&sent.handle.session_id).await?.metadata,
            before.metadata
        );
        assert_eq!(
            reads.calls.load(Ordering::SeqCst),
            calls,
            "retry must not read unavailable parent"
        );
        reads.fail.store(false, Ordering::SeqCst);
    }
    Ok(())
}

#[tokio::test]
async fn nats_experiment_unavailable_or_malformed_parent_fails_actual_new_creation() -> Result<()> {
    let mut fixture = Fixture::new().await?;
    let parent = fixture
        .parent("bad-parent", Some(assigned(ExperimentArm::Variant)))
        .await?;
    let reads = ParentReads::install(&mut fixture, &parent).await?;
    reads.unavailable();
    for generated in [true, false] {
        // A generated request reserves a timestamp candidate, so checking one
        // explicit ID is not enough: compare the whole bucket around the attempt.
        let keys_before = fixture.metadata_keys().await?;
        let mut args = json!({"message":"work"});
        if !generated {
            args["session_id"] = json!("must-not-exist");
        }
        let request = fixture
            .request(
                "session_send",
                &format!("unavailable-{generated}"),
                &parent,
                args,
            )
            .await?;
        let error = fixture
            .send(&request, fixture.context(&request).await?)
            .await
            .err()
            .context("must fail")?;
        assert!(
            error.to_string().contains("load parent session metadata"),
            "{error}"
        );
        assert!(fixture
            .toolset
            .session_metadata
            .get(&harnx_core::session_identity::session_key(
                Some("metis"),
                "must-not-exist"
            ))
            .await?
            .is_none());
        assert_eq!(
            fixture.metadata_keys().await?,
            keys_before,
            "failed parent read must not create any child record (generated={generated})"
        );
    }
    reads.fail.store(false, Ordering::SeqCst);
    let record = fixture
        .toolset
        .session_metadata
        .get(&parent)
        .await?
        .context("parent")?;
    let mut malformed = serde_json::to_value(record.metadata)?;
    malformed["extensions"][crate::nats_session_metadata::SESSION_PROPERTIES_NAMESPACE]
        ["_experiment"]["value"] = json!({"state":"assigned","label":"family","arm":"forged"});
    fixture
        .toolset
        .session_metadata
        .kv_store()
        .put(
            &metadata_key(&parent),
            serde_json::to_vec(&malformed)?.into(),
        )
        .await?;
    let keys_before = fixture.metadata_keys().await?;
    let request = fixture
        .request(
            "session_send",
            "malformed",
            &parent,
            json!({"message":"work"}),
        )
        .await?;
    let error = fixture
        .send(&request, fixture.context(&request).await?)
        .await
        .err()
        .context("must fail")?;
    assert!(
        error.to_string().contains("load parent session metadata"),
        "{error}"
    );
    assert_eq!(
        fixture.metadata_keys().await?,
        keys_before,
        "malformed parent must not create any child record"
    );
    Ok(())
}

#[tokio::test]
async fn nats_experiment_hidden_parent_forgery_and_trusted_disagreement_dispatch_nothing(
) -> Result<()> {
    let fixture = Fixture::new().await?;
    for tool in ["session_new", "session_prompt", "session_send"] {
        let args = if tool == "session_new" {
            json!({"__harnx_parent_session_id":"forged"})
        } else {
            json!({"message":"work","session_id":"untouched","__harnx_parent_session_id":"forged"})
        };
        let request = fixture
            .request(tool, &format!("forged-{tool}"), "trusted", args)
            .await?;
        let mut context = fixture.context(&request).await?;
        let error = fixture
            .invoke_public(&request, context.clone())
            .await
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("parent session argument disagrees"),
            "{error}"
        );
        assert!(matches!(error, ToolInvokeError::Recoverable(_)));
        context.invoking_session_id = None;
        let error = fixture
            .invoke_public(&request, context.clone())
            .await
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("parent session argument disagrees"),
            "{error}"
        );
        context.invoking_session_id = Some("transport".into());
        context.invoking_session = Some(harnx_toolset::SessionRef {
            agent: Some("parent".into()),
            session_id: "identity".into(),
        });
        let error = fixture.invoke_public(&request, context).await.unwrap_err();
        assert!(error.to_string().contains("identity disagrees"), "{error}");
    }
    assert!(
        fixture.toolset.session_metadata.list().await?.is_empty(),
        "public rejection must not reserve any generated or explicit child"
    );
    assert_stream_absent(
        &fixture.js,
        &harnx_core::session_identity::session_key(Some("metis"), "untouched"),
    )
    .await?;
    Ok(())
}

async fn assert_stream_absent(js: &jetstream::Context, key: &str) -> Result<()> {
    let name = crate::nats_session_log::stream_name_for_session(key);
    match js.get_stream(&name).await {
        Err(error) if crate::nats_admin::stream_missing(&error.kind()) => Ok(()),
        Err(error) => Err(error.into()),
        Ok(_) => anyhow::bail!("rejected creation opened transcript stream {name}"),
    }
}

#[tokio::test]
async fn nats_experiment_explicit_preparation_failure_recheck_preserves_claim_guard_and_no_dispatch(
) -> Result<()> {
    for patch_bearing in [true, false] {
        let mut fixture = Fixture::new().await?;
        let parent = fixture
            .parent("race", Some(assigned(ExperimentArm::Variant)))
            .await?;
        let reads = ParentReads::install(&mut fixture, &parent).await?;
        reads.pause();
        reads.unavailable();
        let mut args = json!({"message":"must not append for loser", "session_id":"race-winner"});
        if patch_bearing {
            args["metadata"] = patch_json();
        }
        let request = fixture
            .request("session_send", "loser", &parent, args)
            .await?;
        let context = fixture.context(&request).await?;
        let store = SessionMetadataStore::ensure(&fixture.js, 1).await?;
        let create_winner = async {
            reads.reached().await?;
            let initializer = SessionInitializer::named("metis", Default::default())
                .with_creation_invocation("foreign-winner")
                .with_experiment_state(assigned(ExperimentArm::Baseline))?;
            let metadata = SessionMetadata::new("race-winner", initializer);
            store.create(&metadata).await?.context("winner creates")?;
            store
                .kv_store()
                .purge(crate::nats_session_metadata::activity_key(
                    &metadata.storage_key(),
                ))
                .await?;
            // Prove the loser cannot create a previously absent winner stream.
            assert_stream_absent(&fixture.js, &metadata.storage_key()).await?;
            reads.release.notify_one();
            Ok::<_, anyhow::Error>(metadata)
        };
        let (result, winner) = tokio::join!(fixture.send(&request, context), create_winner);
        let winner = winner?;
        if patch_bearing {
            let error = result.err().context("patch-bearing loser must conflict")?;
            assert!(
                error
                    .to_string()
                    .contains("created by a competing invocation"),
                "{error}"
            );
            let events = crate::nats_session_log::NatsSessionLog::new(
                fixture.js.clone(),
                winner.storage_key(),
            )
            .load_events_latest_async()
            .await?;
            assert!(events.is_empty(), "loser appended no prompt");
            assert_stream_absent(&fixture.js, &winner.storage_key()).await?;
            assert!(
                store.get_activity(&winner.storage_key()).await?.is_none(),
                "rejected loser must not repair winner activity"
            );
            assert!(
                store
                    .admission(&winner.storage_key(), "loser")
                    .await?
                    .is_none(),
                "loser never dispatched"
            );
        } else {
            assert_eq!(
                result?.handle.session_id, "race-winner",
                "metadata-free call may reuse winner"
            );
        }
        assert_eq!(
            fixture.record("race-winner").await?.metadata,
            winner,
            "winner is never restamped"
        );
    }
    Ok(())
}

#[tokio::test]
async fn nats_experiment_generated_preparation_failure_accepts_only_own_reservation_winner(
) -> Result<()> {
    for same_invocation in [true, false] {
        let mut fixture = Fixture::new().await?;
        let parent = fixture
            .parent("race", Some(assigned(ExperimentArm::Variant)))
            .await?;
        let reads = ParentReads::install(&mut fixture, &parent).await?;
        reads.pause();
        reads.unavailable();
        let store = SessionMetadataStore::ensure(&fixture.js, 1).await?;
        let started_at_ms = 1_735_689_600_000;
        let candidate =
            crate::utils::session_name::encode_timestamp_session_id(started_at_ms / 1000);
        let create_winner = async {
            reads.reached().await?;
            let initializer = SessionInitializer::named("metis", Default::default())
                .with_creation_invocation(if same_invocation {
                    "our-call"
                } else {
                    "foreign-call"
                })
                .with_experiment_state(assigned(ExperimentArm::Baseline))?;
            let metadata = SessionMetadata::new(&candidate, initializer);
            store.create(&metadata).await?.context("winner creates")?;
            reads.release.notify_one();
            Ok::<_, anyhow::Error>(metadata)
        };
        let (result, winner) = tokio::join!(
            fixture.toolset.reserve_child_session_id(
                Some(&parent),
                None,
                None,
                "our-call",
                started_at_ms
            ),
            create_winner
        );
        let winner = winner?;
        if same_invocation {
            assert_eq!(result?, candidate);
        } else {
            assert!(result
                .err()
                .context("foreign candidate is not our winner")?
                .to_string()
                .contains("load parent session metadata"));
        }
        assert_eq!(fixture.record(&candidate).await?.metadata, winner);
        assert_eq!(reads.calls.load(Ordering::SeqCst), 1);
    }
    Ok(())
}

#[tokio::test]
async fn nats_experiment_generated_occupied_candidate_retries_then_caches_one_parent_snapshot(
) -> Result<()> {
    let mut fixture = Fixture::new().await?;
    let parent = fixture
        .parent("collisions", Some(assigned(ExperimentArm::Variant)))
        .await?;
    let reads = ParentReads::install(&mut fixture, &parent).await?;
    let started_at_ms = 1_735_689_600_000;
    let first = crate::utils::session_name::encode_timestamp_session_id(started_at_ms / 1000);
    let unrelated = SessionMetadata::new(
        &first,
        SessionInitializer::named("metis", Default::default())
            .with_creation_invocation("unrelated"),
    );
    fixture.toolset.session_metadata.create(&unrelated).await?;
    reads.pause();
    let second = crate::utils::session_name::encode_timestamp_session_id(started_at_ms / 1000 + 1);
    let store = SessionMetadataStore::ensure(&fixture.js, 1).await?;
    let create_competitor = async {
        reads.reached().await?;
        let competitor = SessionMetadata::new(
            &second,
            SessionInitializer::named("metis", Default::default())
                .with_creation_invocation("competing-after-absence"),
        );
        store
            .create(&competitor)
            .await?
            .context("competitor creates")?;
        reads.hold.store(false, Ordering::SeqCst);
        reads.release.notify_one();
        Ok::<_, anyhow::Error>(competitor)
    };
    let (id, competitor) = tokio::join!(
        fixture.toolset.reserve_child_session_id(
            Some(&parent),
            None,
            None,
            "new-call",
            started_at_ms
        ),
        create_competitor
    );
    let id = id?;
    let competitor = competitor?;
    assert_eq!(
        id,
        crate::utils::session_name::encode_timestamp_session_id(started_at_ms / 1000 + 2)
    );
    assert_eq!(fixture.record(&second).await?.metadata, competitor);
    fixture
        .assert_initial(&id, &assigned(ExperimentArm::Variant))
        .await?;
    reads.unavailable();
    assert_eq!(
        fixture
            .toolset
            .reserve_child_session_id(Some(&parent), None, None, "new-call", started_at_ms)
            .await?,
        id
    );
    assert_eq!(reads.calls.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.record(&first).await?.metadata, unrelated);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nats_experiment_sync_new_prompt_grandchildren_and_checkpointless_retries_keep_inherited_treatment(
) -> Result<()> {
    use crate::nats_worker::tests::{
        env_lock, seed_remote_config, spawn_metis_worker_with_call_fn, subagent_test_env,
    };
    let _lock = env_lock().await;
    let mut fixture = Fixture::new().await?;
    let seeded = seed_remote_config(fixture.server.url());
    std::fs::write(seeded.config_dir().join("agents/metis.md"), "---\nmodel: test:test-model\nexperiment:\n  label: family\n  patches: '.instructions = \"variant prompt\"'\n---\nbaseline prompt\n")?;
    let _env = subagent_test_env(fixture.server.url(), &seeded);
    let call_fn: crate::agent_loop::AgentCallFn = Arc::new(|_, config, _| {
        let cfg = config.read();
        let agent = cfg.extract_agent();
        let telemetry = agent
            .experiment_telemetry()
            .expect("inherited assignment reaches worker");
        let response = format!(
            "{}:{}:{}",
            telemetry.label,
            if telemetry.applied {
                "variant"
            } else {
                "baseline"
            },
            agent.instructions_template().trim()
        );
        Box::pin(async move { Ok((response, None, vec![], Default::default())) })
    });
    let daemon = spawn_metis_worker_with_call_fn(fixture.server.url(), call_fn);
    let parent = fixture
        .parent("sync-parent", Some(assigned(ExperimentArm::Variant)))
        .await?;
    let reads = ParentReads::install(&mut fixture, &parent).await?;
    for (index, tool) in ["session_new", "session_prompt", "session_prompt"]
        .into_iter()
        .enumerate()
    {
        sync_create_retry_and_grandchild(&fixture, &parent, &reads, index, tool).await?;
    }
    assert_eq!(
        reads.calls.load(Ordering::SeqCst),
        3,
        "one parent snapshot for each initial create"
    );
    sync_treatments_match_label_and_arm(&fixture, &parent, seeded.config_dir()).await?;
    daemon.abort();
    let _ = daemon.await;
    Ok(())
}

#[tokio::test]
async fn nats_experiment_child_patch_cannot_override_state_and_existing_legacy_stays_absent(
) -> Result<()> {
    let mut fixture = Fixture::new().await?;
    let parent = fixture
        .parent("patches", Some(assigned(ExperimentArm::Variant)))
        .await?;
    let mut initializer = SessionInitializer::named("metis", Default::default());
    initializer.properties = Default::default();
    let mut legacy = SessionMetadata::new("legacy-child", initializer);
    remove_experiment(&mut legacy);
    fixture.toolset.session_metadata.create(&legacy).await?;
    let reads = ParentReads::install(&mut fixture, &parent).await?;
    reads.unavailable();
    let request = fixture
        .request(
            "session_send",
            "legacy-resume",
            &parent,
            json!({"message":"work", "session_id":"legacy-child"}),
        )
        .await?;
    fixture
        .send(&request, fixture.context(&request).await?)
        .await?;
    assert_eq!(
        experiment_state(&fixture.record("legacy-child").await?.metadata)?,
        None
    );
    assert_eq!(reads.calls.load(Ordering::SeqCst), 0);
    for tool in ["session_new", "session_prompt", "session_send"] {
        let mut args = json!({"metadata":{"properties":{"set":[{"name":"_experiment", "value":{"state":"none"}, "inherit":false}]}}});
        if tool != "session_new" {
            args["message"] = json!("work");
        }
        let request = fixture
            .request(tool, &format!("override-{tool}"), &parent, args)
            .await?;
        let context = fixture.context(&request).await?;
        let error = match tool {
            "session_new" => {
                fixture
                    .toolset
                    .session_new(request.args, CancellationToken::new(), context)
                    .await
            }
            "session_prompt" => {
                fixture
                    .toolset
                    .session_prompt(request.args, CancellationToken::new(), context)
                    .await
            }
            _ => fixture.send(&request, context).await.map(|_| Value::Null),
        }
        .unwrap_err();
        assert!(
            error.to_string().contains("invalid child session metadata"),
            "{error}"
        );
    }
    assert_eq!(
        reads.calls.load(Ordering::SeqCst),
        0,
        "patch validation does not reach initializer"
    );
    Ok(())
}

async fn sync_create_retry_and_grandchild(
    fixture: &Fixture,
    parent: &str,
    reads: &ParentReads,
    index: usize,
    tool: &str,
) -> Result<()> {
    let mut args = if tool == "session_new" {
        json!({"metadata":patch_json()})
    } else {
        json!({"message":"work", "metadata":patch_json()})
    };
    if index == 2 {
        args["session_id"] = json!("explicit-sync");
    }
    let request = fixture
        .request(tool, &format!("sync-{index}"), parent, args)
        .await?;
    let context = fixture.context(&request).await?;
    let value = fixture.invoke_sync(&request, context).await?;
    assert_eq!(value["response"], "family:variant:variant prompt");
    let id = value["session_id"].as_str().context("child id")?;
    fixture
        .assert_initial(id, &assigned(ExperimentArm::Variant))
        .await?;
    let before = fixture.record(id).await?;
    reads.unavailable();
    let count = reads.calls.load(Ordering::SeqCst);
    let mut replay = fixture.context(&request).await?;
    replay.checkpoint = None;
    let again = fixture.invoke_sync(&request, replay).await?;
    assert_eq!(again["session_id"], value["session_id"]);
    assert_eq!(again["response"], value["response"]);
    assert_eq!(reads.calls.load(Ordering::SeqCst), count);
    assert_eq!(fixture.record(id).await?.metadata, before.metadata);
    reads.fail.store(false, Ordering::SeqCst);
    let grandchild = fixture
        .request(
            "session_prompt",
            &format!("grandchild-{index}"),
            &before.metadata.storage_key(),
            json!({"message":"work"}),
        )
        .await?;
    let value = fixture
        .toolset
        .session_prompt(
            grandchild.args.clone(),
            CancellationToken::new(),
            fixture.context(&grandchild).await?,
        )
        .await?;
    assert_eq!(value["response"], "family:variant:variant prompt");
    fixture
        .assert_initial(
            value["session_id"].as_str().context("grandchild id")?,
            &assigned(ExperimentArm::Variant),
        )
        .await?;
    Ok(())
}

async fn sync_treatments_match_label_and_arm(
    fixture: &Fixture,
    parent: &str,
    config_dir: &std::path::Path,
) -> Result<()> {
    let baseline = fixture
        .parent("baseline", Some(assigned(ExperimentArm::Baseline)))
        .await?;
    for (index, label) in ["family", "different"].into_iter().enumerate() {
        if index == 1 {
            std::fs::write(config_dir.join("agents/metis.md"), "---\nmodel: test:test-model\nexperiment:\n  label: different\n  patches: '.instructions = \"must not apply\"'\n---\nbaseline prompt\n")?;
        }
        for (arm, parent) in [
            (ExperimentArm::Baseline, baseline.as_str()),
            (ExperimentArm::Variant, parent),
        ] {
            let request = fixture
                .request(
                    "session_prompt",
                    &format!("arm-{label}-{arm:?}"),
                    parent,
                    json!({"message":"work"}),
                )
                .await?;
            let value = fixture
                .toolset
                .session_prompt(
                    request.args.clone(),
                    CancellationToken::new(),
                    fixture.context(&request).await?,
                )
                .await?;
            assert_eq!(
                value["response"],
                if label == "family" && arm == ExperimentArm::Variant {
                    "family:variant:variant prompt"
                } else {
                    "family:baseline:baseline prompt"
                }
            );
            fixture
                .assert_initial(
                    value["session_id"].as_str().context("child id")?,
                    &assigned(arm),
                )
                .await?;
        }
    }
    Ok(())
}
