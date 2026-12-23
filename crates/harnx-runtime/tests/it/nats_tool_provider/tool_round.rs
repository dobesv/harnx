//! A tool round journals each NATS call under the sequence of the `ToolCalls`
//! entry that made it, which is where wind-up and replay look for the row.
use super::*;
use futures_util::StreamExt;
use harnx_core::session::SessionLogEntry;
use harnx_core::tool::{NoopToolProgress, ToolCallOrigin, ToolReplay};
use harnx_runtime::config::session::SessionAppendSink;
use harnx_runtime::config::GlobalConfig;
use harnx_runtime::nats_session_log::NatsSessionLog;
use harnx_runtime::tool::{CompletionText, ToolRoundParams, ToolRoundPersistence};
use harnx_runtime::{AgentLoopContext, LoopResult, PendingToolRound, ToolApprovalDecision};
use harnx_toolset_server::invocation_journal::InvocationJournal;

#[path = "tool_round/coalesce.rs"]
mod coalesce;
#[path = "tool_round/compaction.rs"]
mod compaction;
#[path = "tool_round/failed_round.rs"]
mod failed_round;
#[path = "tool_round/no_middleware.rs"]
mod no_middleware;
#[path = "tool_round/selection.rs"]
mod selection;

/// A session whose log lives on the broker, and a time tool server registered
/// under the scope its tool rounds discover.
struct RoundHarness {
    _server: common::NatsServerHandle,
    _env: EnvGuard,
    tool_server: tokio::task::JoinHandle<Result<()>>,
    jetstream: async_nats::jetstream::Context,
    instance_id: ServerScope,
    config: GlobalConfig,
    storage_key: String,
}

impl RoundHarness {
    async fn start() -> Result<Option<Self>> {
        Self::start_with_toolset(TimeToolset::new(), "____time").await
    }

    async fn start_with_toolset(
        toolset: impl Toolset + 'static,
        identity: &str,
    ) -> Result<Option<Self>> {
        let Some(server) = common::spawn_nats_server_with_options(common::SpawnNatsServerOptions {
            auth_token: Some(TOKEN.to_string()),
        })
        .await?
        else {
            return Ok(None);
        };
        let instance_id = ServerScope::new();
        let env = EnvGuard::install(server.url(), TOKEN, &instance_id);
        let server_url = server.url.clone();
        let server_instance = instance_id.clone();
        let tool_server = tokio::spawn(async move {
            serve_over_nats(toolset, server_instance, &server_url, TOKEN).await
        });
        let client = async_nats::ConnectOptions::new()
            .token(TOKEN.to_string())
            .connect(server.url())
            .await?;
        wait_for_registry(&client, &instance_id, identity).await?;

        let jetstream = async_nats::jetstream::new(client);
        let store = SessionMetadataStore::ensure(&jetstream, 1).await?;
        let metadata = SessionMetadata::new(
            format!("tool-round-{}", uuid::Uuid::new_v4()),
            SessionInitializer::named("metis", Default::default()),
        );
        store.create(&metadata).await?;
        let storage_key = metadata.storage_key();
        let sink = Arc::new(generation::fenced_backend(&jetstream, &storage_key).await?)
            as Arc<dyn SessionAppendSink>;
        let mut session = metadata.base_session();
        session.set_use_tools(Some(vec!["*".into()]));
        session.runtime = Some(Arc::new(sink));
        let config = Arc::new(ConfigLock::new(Config::default()));
        config.write().session = Some(session);
        Ok(Some(Self {
            _server: server,
            _env: env,
            tool_server,
            jetstream,
            instance_id,
            config,
            storage_key,
        }))
    }

    async fn seed_saved_round(
        &self,
        input: &harnx_runtime::config::input::Input,
        output: &str,
        calls: &[ToolCall],
        approval_requests: &[(&str, &str)],
    ) -> Result<u64> {
        let lookup_id = approval_requests
            .first()
            .map(|(id, _)| *id)
            .unwrap_or_default();
        self.config
            .write()
            .append_session_tool_calls(input, output, None, calls)?;
        let seq = self.tool_calls_seq(lookup_id).await?;
        for &(id, summary) in approval_requests {
            self.log()
                .append_event_async(&SessionLogEntry::HitlApprovalRequested {
                    tool_call_id: id.to_string(),
                    summary: summary.to_string(),
                    fence_token: 0,
                })
                .await?;
        }
        Ok(seq)
    }

    /// A prompt in this session: with no agent named, it saves to the session.
    fn input(&self) -> harnx_runtime::config::input::Input {
        harnx_runtime::config::input::from_str(&self.config, "what time is it", None)
    }

    /// Run one tool round through the runtime, as an agent turn does.
    async fn run_round(
        &self,
        calls: Vec<ToolCall>,
        persistence: ToolRoundPersistence,
    ) -> Result<()> {
        self.run_guarded_round(calls, persistence, None).await
    }

    /// [`Self::run_round`] under a turn's loop guard.
    async fn run_guarded_round(
        &self,
        calls: Vec<ToolCall>,
        persistence: ToolRoundPersistence,
        tool_loop_guard: Option<harnx_runtime::tool_loop_guard::ToolLoopGuardHandle>,
    ) -> Result<()> {
        let input = self.input();
        let abort = create_abort_signal();
        harnx_runtime::tool::execute_tool_round_with_persistence(
            ToolRoundParams {
                config: &self.config,
                instance_id: &self.instance_id,
                input: &input,
                completion: CompletionText {
                    output: "checking the time",
                    thought: None,
                },
                abort_signal: &abort,
                working_dir: None,
                prepare_handoff_fn: None,

                pending_async_context: None,
                tool_loop_guard,
            },
            calls,
            persistence,
        )
        .await?;
        Ok(())
    }

    /// An agent turn in this session whose model answers once the tools ran.
    fn loop_context(&self) -> AgentLoopContext {
        AgentLoopContext {
            config: self.config.clone(),
            instance_id: self.instance_id.clone(),
            abort_signal: create_abort_signal(),
            token_budget: None,
            usage_at_start: Default::default(),
            call_fn: Some(Arc::new(|_input, _config, _abort| {
                Box::pin(async {
                    Ok((
                        "It is noon.".to_string(),
                        None,
                        Vec::new(),
                        Default::default(),
                    ))
                })
            })),
            on_tool_round: None,
            on_text_response: None,
            initial_with_embeddings: false,
            initial_resume_count: 0,
            max_resume: Some(0),
            prepare_handoff_fn: None,

            pending_async_context: None,
            surface_notes: None,
            working_dir: None,
            tool_loop_guard: Default::default(),
            pending_input_probe: None,
        }
    }

    fn log(&self) -> NatsSessionLog {
        NatsSessionLog::new_with_replicas(self.jetstream.clone(), &self.storage_key, 1)
    }

    /// Sequence of the `ToolCalls` entry holding `call_id`.
    async fn tool_calls_seq(&self, call_id: &str) -> Result<u64> {
        let entries = self.log().load_events_async().await?;
        entries
            .iter()
            .find_map(|(seq, entry)| match entry {
                SessionLogEntry::ToolCalls { calls, .. }
                    if calls.iter().any(|call| call.id.as_deref() == Some(call_id)) =>
                {
                    Some(*seq)
                }
                _ => None,
            })
            .with_context(|| format!("no ToolCalls entry holds {call_id}"))
    }

    /// The round the journal recorded for the transcript call `call_id`.
    async fn journaled_round(&self, call_id: &str) -> Result<Option<u64>> {
        let rows = InvocationJournal::ensure(&self.jetstream, 1)
            .await?
            .records_for_session(&self.storage_key)
            .await?;
        Ok(rows
            .iter()
            .find(|row| row.request.tool_call_id.as_deref() == Some(call_id))
            .map(|row| row.tool_round))
    }

    /// Requests to create the journal's bucket, which is what opening the
    /// journal sends the server.
    async fn journal_bucket_creates(&self) -> Result<async_nats::Subscriber> {
        let creates = self
            .jetstream
            .client()
            .subscribe(format!(
                "$JS.API.STREAM.CREATE.KV_{}",
                harnx_toolset_server::invocation_journal::BUCKET
            ))
            .await?;
        // The server handles one connection's messages in order, so once it
        // answers a round trip it has registered the subscription.
        self.jetstream.query_account().await?;
        Ok(creates)
    }

    /// How many requests to create the journal's bucket `creates` has seen.
    async fn journal_bucket_opens(&self, mut creates: async_nats::Subscriber) -> Result<usize> {
        // Once the server answers a round trip on the subscription's own
        // connection, it has queued to it every request made before.
        self.jetstream.query_account().await?;
        let mut seen = 0;
        while let Ok(Some(_)) =
            tokio::time::timeout(Duration::from_millis(100), creates.next()).await
        {
            seen += 1;
        }
        Ok(seen)
    }

    async fn stop(self) {
        self.tool_server.abort();
        let _ = self.tool_server.await;
    }
}

fn time_call(id: &str) -> ToolCall {
    ToolCall::new(
        "time_get_current_time".to_string(),
        json!({"timezone": "UTC"}),
        Some(id.to_string()),
        None,
    )
}

/// Dispatch takes the round its caller hands in and reads no transcript to
/// find one. The transcript here holds each call in a `ToolCalls` entry at
/// another sequence, which is what a scan of it would record; a call no round
/// made records zero.
#[tokio::test(flavor = "multi_thread")]
async fn dispatch_journals_the_round_it_is_handed() -> Result<()> {
    let Some(harness) = RoundHarness::start().await? else {
        return Ok(());
    };
    for call_id in ["in-round", "no-round"] {
        harness
            .log()
            .append_event_async(&SessionLogEntry::ToolCalls {
                text: String::new(),
                thought: None,
                calls: vec![time_call(call_id)],
                timestamp: None,
                fence_token: None,
            })
            .await?;
    }
    let config = harness.config.read().clone();
    let provider = NatsToolProvider::discover(
        &config,
        harness.instance_id.clone(),
        NatsInFlightCalls::for_instance(&harness.instance_id),
        None,
    )
    .await?;

    for (call_id, tool_round) in [("in-round", Some(7)), ("no-round", None)] {
        provider
            .call_tool_with_progress(
                "time_get_current_time",
                json!({"timezone": "UTC"}),
                ToolCallOrigin {
                    structured_result: false,
                    tool_call_id: Some(call_id),
                    tool_round,
                },
                &create_abort_signal(),
                Arc::new(NoopToolProgress),
            )
            .await
            .map_err(tool_error)?;
    }

    assert_eq!(harness.journaled_round("in-round").await?, Some(7));
    assert_eq!(harness.journaled_round("no-round").await?, Some(0));
    harness.stop().await;
    Ok(())
}

/// Opening the journal asks the server to create its bucket, a request the
/// cluster's meta leader has to answer. A provider keeps the journal it
/// opened, so the calls it journals, the partial result it reads back for a
/// failed call and a replay all share one open.
#[tokio::test(flavor = "multi_thread")]
async fn a_provider_opens_the_journal_once_for_all_its_calls() -> Result<()> {
    let Some(harness) = RoundHarness::start().await? else {
        return Ok(());
    };
    let config = harness.config.read().clone();
    let provider = NatsToolProvider::discover(
        &config,
        harness.instance_id.clone(),
        NatsInFlightCalls::for_instance(&harness.instance_id),
        None,
    )
    .await?;
    let creates = harness.journal_bucket_creates().await?;

    for (call_id, timezone) in [
        ("first", "UTC"),
        ("second", "UTC"),
        ("failing", "Mars/Olympus"),
    ] {
        let outcome = provider
            .call_tool_with_progress(
                "time_get_current_time",
                json!({"timezone": timezone}),
                ToolCallOrigin {
                    structured_result: false,
                    tool_call_id: Some(call_id),
                    tool_round: Some(3),
                },
                &create_abort_signal(),
                Arc::new(NoopToolProgress),
            )
            .await;
        if call_id == "failing" {
            assert!(
                matches!(outcome, Err(ToolError::Recoverable(_))),
                "an unknown timezone fails the call recoverably"
            );
        } else {
            outcome.map_err(tool_error)?;
        }
    }
    let first = time_call("first");
    provider
        .replay_tool_call(
            ToolReplay {
                session_id: &harness.storage_key,
                tool_round: 3,
                call: &first,
                worker_id: None,
                fence_token: None,
                authorization: None,
            },
            &create_abort_signal(),
        )
        .await
        .map_err(tool_error)?
        .context("the first call's saved reply")?;

    assert_eq!(
        harness.journal_bucket_opens(creates).await?,
        1,
        "journal bucket opens"
    );
    harness.stop().await;
    Ok(())
}

/// A new round appends its `ToolCalls` entry and dispatches each call under
/// that entry's sequence, not the position the entry was expected to take.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_round_journals_its_calls_under_the_entry_it_appended() -> Result<()> {
    let Some(harness) = RoundHarness::start().await? else {
        return Ok(());
    };
    harness
        .run_round(
            vec![time_call("new-round")],
            ToolRoundPersistence::AppendCalls,
        )
        .await?;

    let appended = harness.tool_calls_seq("new-round").await?;
    assert_eq!(harness.journaled_round("new-round").await?, Some(appended));
    harness.stop().await;
    Ok(())
}

/// An approved round was appended before it waited for approval, and the log
/// moved on since. Resuming it dispatches its calls under the entry they came
/// from, not the log's tail.
#[tokio::test(flavor = "multi_thread")]
async fn an_approved_round_journals_its_calls_under_the_entry_that_made_them() -> Result<()> {
    let Some(harness) = RoundHarness::start().await? else {
        return Ok(());
    };
    let calls = vec![time_call("approved")];
    let input = harness.input();
    let seq = harness
        .seed_saved_round(
            &input,
            "checking the time",
            &calls,
            &[("approved", "Check the time")],
        )
        .await?;

    let result = harnx_runtime::continue_agent_loop_from_tool_round(
        &harness.loop_context(),
        input,
        PendingToolRound {
            seq,
            output: "checking the time".to_string(),
            thought: None,
            calls,
        },
        vec![ToolApprovalDecision {
            tool_call_id: "approved".to_string(),
            approved: true,
            reason: None,
        }],
        std::collections::BTreeSet::from(["approved".to_string()]),
    )
    .await?;

    assert!(matches!(result, LoopResult::Completed));
    assert_eq!(harness.journaled_round("approved").await?, Some(seq));
    harness.stop().await;
    Ok(())
}

/// Recovery logic in agent_loop: preseed approvals before engine dispatch,
/// deny synthetic blocked result, unresolved stay pending (D6).
#[tokio::test(flavor = "multi_thread")]
async fn an_old_round_with_approved_and_denied_calls_completes_and_records_both() -> Result<()> {
    let Some(harness) = RoundHarness::start().await? else {
        return Ok(());
    };
    let calls = vec![time_call("call-approved"), time_call("call-denied")];
    let input = harness.input();
    let seq = harness
        .seed_saved_round(
            &input,
            "mixed round",
            &calls,
            &[
                ("call-approved", "Check time approved"),
                ("call-denied", "Check time denied"),
            ],
        )
        .await?;

    let pending_round = PendingToolRound {
        seq,
        output: "mixed round".to_string(),
        thought: None,
        calls,
    };

    // 1. If any call remains unresolved in pending_interrupt_ids, stays pending
    let pending_result = harnx_runtime::continue_agent_loop_from_tool_round(
        &harness.loop_context(),
        input.clone(),
        pending_round.clone(),
        vec![ToolApprovalDecision {
            tool_call_id: "call-approved".to_string(),
            approved: true,
            reason: None,
        }],
        std::collections::BTreeSet::from(["call-approved".to_string(), "call-denied".to_string()]),
    )
    .await?;
    assert!(matches!(
        pending_result,
        LoopResult::AwaitingHitlApproval { ref tool_call_id } if tool_call_id == "call-denied"
    ));

    // 2. When both approved and denied decisions are provided, round completes
    let result = harnx_runtime::continue_agent_loop_from_tool_round(
        &harness.loop_context(),
        input,
        pending_round,
        vec![
            ToolApprovalDecision {
                tool_call_id: "call-approved".to_string(),
                approved: true,
                reason: None,
            },
            ToolApprovalDecision {
                tool_call_id: "call-denied".to_string(),
                approved: false,
                reason: Some("operator denied call".to_string()),
            },
        ],
        std::collections::BTreeSet::from(["call-approved".to_string(), "call-denied".to_string()]),
    )
    .await?;

    assert!(matches!(result, LoopResult::Completed));
    assert_eq!(harness.journaled_round("call-approved").await?, Some(seq));
    let entries = harness.log().load_events_async().await?;
    let tool_results = entries
        .iter()
        .find_map(|(_, entry)| match entry {
            SessionLogEntry::ToolResults { results, .. } => Some(results),
            _ => None,
        })
        .expect("persisted ToolResults");
    assert_eq!(tool_results.len(), 2);
    let approved_res = tool_results
        .iter()
        .find(|r| r.id.as_deref() == Some("call-approved"))
        .expect("approved result");
    assert!(approved_res.output.to_string().contains("time"));
    let denied_res = tool_results
        .iter()
        .find(|r| r.id.as_deref() == Some("call-denied"))
        .expect("denied result");
    assert_eq!(denied_res.output["error"], "operator denied call");
    assert_eq!(denied_res.output["blocked_by_hook"], true);

    harness.stop().await;
    Ok(())
}

/// Resume can discover tools before another completion prepares its catalog.
/// Selection still admits only canonical advertised names, not provider aliases.
#[tokio::test(flavor = "multi_thread")]
async fn resumed_round_selects_discovered_tools_but_rejects_undeclared_aliases() -> Result<()> {
    let Some(harness) = RoundHarness::start().await? else {
        return Ok(());
    };
    harness
        .config
        .write()
        .session
        .as_mut()
        .unwrap()
        .set_use_tools(Some(vec!["time_get_current_time".into()]));
    let denied = [
        ("alias", "get_current_time"),
        ("unselected", "time_convert_time"),
        ("qualified-alias", "other__time_get_current_time"),
    ];
    let mut calls = vec![time_call("selected")];
    calls.extend(denied.iter().map(|(id, name)| {
        ToolCall::new(
            (*name).into(),
            json!({"timezone": "UTC"}),
            Some((*id).into()),
            None,
        )
    }));
    harness
        .run_round(calls, ToolRoundPersistence::AppendCalls)
        .await?;
    assert!(harness.journaled_round("selected").await?.is_some());
    let entries = harness.log().load_events_async().await?;
    for (id, _) in denied {
        assert_eq!(harness.journaled_round(id).await?, None);
        let result = entries
            .iter()
            .find_map(|(_, entry)| match entry {
                SessionLogEntry::ToolResults { results, .. } => results
                    .iter()
                    .find(|result| result.id.as_deref() == Some(id)),
                _ => None,
            })
            .context("denied call has a persisted tool result")?;
        assert_eq!(result.output["is_error"], true, "{result:?}");
    }
    harness.stop().await;
    Ok(())
}
