//! Exercise both shared synchronous entry points against a real child worker.
use super::super::response_fit::RESULT_MAX_BYTES;
use super::*;

fn large_reply() -> String {
    (0..9_000)
        .map(|index| format!("row-{index:05}: quote=\" slash=\\ multibyte=😀中\n"))
        .chain(std::iter::once("OMITTED_CHILD_SUFFIX_73519\n".into()))
        .collect()
}

fn large_reply_model() -> crate::agent_loop::AgentCallFn {
    Arc::new(|_, _, _| Box::pin(async { Ok((large_reply(), None, vec![], Default::default())) }))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nats_both_sync_entry_points_bound_reply_and_recover_suffix_using_only_session_id(
) -> Result<()> {
    let _env_guard = env_lock().await;
    let fixture = prompt_fixture().await?;
    let (daemon, _seeded, _env) = spawn_worker(&fixture.server, large_reply_model()).await?;
    for (index, tool) in ["session_new", "session_prompt"].into_iter().enumerate() {
        let context = ToolInvocationContext {
            call_id: format!("bounded-reply-{index}"),
            run_context: Some(crate::nats_session::test_support::inherited_tool_context()),
            ..Default::default()
        };
        let call = async {
            if tool == "session_new" {
                fixture
                    .toolset
                    .session_new(json!({}), CancellationToken::new(), context)
                    .await
            } else {
                fixture
                    .toolset
                    .session_prompt(
                        json!({"message": "work"}),
                        CancellationToken::new(),
                        context,
                    )
                    .await
            }
        };
        let result = tokio::time::timeout(Duration::from_secs(60), call).await??;
        assert!(serde_json::to_vec(&result)?.len() <= RESULT_MAX_BYTES);
        assert_eq!(result["response_truncated"], true);
        assert!(result.get("prompt_id").is_none());
        let response = result["response"].as_str().context("response")?;
        assert!(large_reply().starts_with(response));
        assert!(!response.contains("OMITTED_CHILD_SUFFIX_73519"));
        let session_id = result["session_id"]
            .as_str()
            .context("returned session_id")?;
        assert_eq!(result["sub_agent"]["session_id"], session_id);
        assert_eq!(result["sub_agent_progress"]["session_id"], session_id);
        assert_eq!(result["sub_agent_progress"]["status"], "done");
        // Start from nothing but the returned session_id. Learn the event index
        // and continuation offsets from session_load, never from a prompt binding.
        recover_reply(&fixture, session_id).await?;
        let durable = fixture.events(session_id).await?;
        assert!(durable.iter().any(|(_, entry)| matches!(entry,
            SessionLogEntry::Message { role: harnx_core::message::MessageRole::Assistant, content, .. }
            if content.to_text() == large_reply()
        )), "original child response remains whole");
    }
    daemon.abort();
    Ok(())
}

async fn recover_reply(fixture: &PromptFixture, session_id: &str) -> Result<()> {
    let page = fixture
        .toolset
        .session_load(json!({"session_id": session_id}))
        .await?;
    assert!(serde_json::to_vec(&page)?.len() <= RESULT_MAX_BYTES);
    let range = page["omitted_ranges"]
        .as_array()
        .context("omissions")?
        .first()
        .context("oversized child response omitted from history preview")?;
    let entry_index = range["entry_index"].as_u64().context("entry_index")?;
    let mut read = json!({"entry_index": entry_index, "byte_offset": 0});
    let mut recovered = String::new();
    for _ in 0..100 {
        let chunk = fixture
            .toolset
            .session_load(json!({
                "session_id": session_id, "read": read
            }))
            .await?;
        assert!(serde_json::to_vec(&chunk)?.len() <= RESULT_MAX_BYTES);
        recovered.push_str(chunk["text"].as_str().context("history chunk")?);
        if chunk["continuation"].is_null() {
            let event: SessionLogEntry = serde_yaml::from_str(&recovered)?;
            let SessionLogEntry::Message { content, .. } = event else {
                anyhow::bail!("reply event");
            };
            assert_eq!(
                content.to_text(),
                large_reply(),
                "real history suffix and full text recovered"
            );
            return Ok(());
        }
        read = chunk["continuation"].clone();
    }
    anyhow::bail!("history continuation failed to converge")
}

#[tokio::test]
async fn nats_impossible_sync_identity_rejects_before_metadata_checkpoint_or_dispatch() -> Result<()>
{
    let fixture = prompt_fixture().await?;
    let before = fixture.toolset.session_metadata.list().await?.len();
    let request = fixture
        .request(
            "preflight-large-identity",
            json!({
                "message": "must not run", "session_id": "x".repeat(RESULT_MAX_BYTES),
                "metadata": patch_json(), "__harnx_parent_session_id": "parent-x"
            }),
        )
        .await?;
    let error = fixture.prompt(&request).await.unwrap_err();
    let ToolInvokeError::Recoverable(message) = error
        .downcast_ref::<ToolInvokeError>()
        .context("tool error")?
    else {
        anyhow::bail!("expected preflight recoverable error");
    };
    assert!(message.contains("Rejected before dispatch"));
    assert!(
        serde_json::to_vec(&json!({"is_error": true, "error": message}))?.len() <= RESULT_MAX_BYTES
    );
    assert_eq!(
        fixture.toolset.session_metadata.list().await?.len(),
        before,
        "no child created"
    );
    assert!(
        fixture
            .journal
            .get(&request)
            .await?
            .context("journal")?
            .checkpoint
            .is_none(),
        "no metadata guard/reservation/checkpoint"
    );
    assert!(
        fixture.js.get_stream("WORK_NOTIFY_local").await.is_err(),
        "no dispatch stream was created"
    );
    Ok(())
}

#[tokio::test]
async fn nats_checkpoint_and_invocation_identity_preflight_precedes_both_sync_dispatches(
) -> Result<()> {
    let fixture = prompt_fixture().await?;
    let before = fixture.toolset.session_metadata.list().await?.len();
    for tool in ["session_new", "session_prompt"] {
        for checkpointed in [false, true] {
            let context = ToolInvocationContext {
                call_id: if checkpointed {
                    "preflight-checkpoint".into()
                } else {
                    "i".repeat(RESULT_MAX_BYTES)
                },
                checkpoint: checkpointed
                    .then(|| json!({"session_id": "s".repeat(RESULT_MAX_BYTES)})),
                run_context: Some(crate::nats_session::test_support::inherited_tool_context()),
                ..Default::default()
            };
            let args = json!({"message": "must not run", "metadata": patch_json()});
            let error = if tool == "session_new" {
                fixture
                    .toolset
                    .session_new(
                        json!({"metadata": patch_json()}),
                        CancellationToken::new(),
                        context,
                    )
                    .await
                    .unwrap_err()
            } else {
                fixture
                    .toolset
                    .session_prompt(args, CancellationToken::new(), context)
                    .await
                    .unwrap_err()
            };
            let ToolInvokeError::Recoverable(message) = error else {
                anyhow::bail!("preflight recoverable error");
            };
            assert!(message.contains("Rejected before dispatch"), "{message}");
            assert_eq!(
                fixture.toolset.session_metadata.list().await?.len(),
                before,
                "no reservation or metadata mutation"
            );
            assert!(fixture.js.get_stream("WORK_NOTIFY_local").await.is_err());
        }
    }
    Ok(())
}

/// Longest call_id whose minimum result fits with `session_id`.
fn longest_fitting_call_id(agent: &str, session_id: &str) -> usize {
    let fits = |len: usize| {
        let source = harnx_core::event::AgentSource {
            agent: agent.into(),
            session_id: Some(session_id.into()),
            model: None,
        };
        super::super::completed_output::preflight(
            session_id,
            json!(source),
            agent,
            &"c".repeat(len),
        )
        .is_ok()
    };
    let (mut low, mut high) = (0, RESULT_MAX_BYTES);
    while low < high {
        let mid = (low + high).div_ceil(2);
        if fits(mid) {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    low
}

#[tokio::test]
async fn nats_unallocated_child_preflight_reserves_generated_session_id() -> Result<()> {
    let fixture = prompt_fixture().await?;
    let agent = fixture.toolset.agent.clone();
    let generated = crate::utils::session_name::generated_session_id_size_bound();
    let len = longest_fitting_call_id(&agent, &generated) + 1;
    // This call_id fits only while the child's ID is still empty.
    assert!(len <= longest_fitting_call_id(&agent, ""));
    let before = fixture.toolset.session_metadata.list().await?.len();
    for tool in ["session_new", "session_prompt"] {
        let context = ToolInvocationContext {
            call_id: "c".repeat(len),
            run_context: Some(crate::nats_session::test_support::inherited_tool_context()),
            ..Default::default()
        };
        let error = if tool == "session_new" {
            fixture
                .toolset
                .session_new(json!({}), CancellationToken::new(), context)
                .await
                .unwrap_err()
        } else {
            fixture
                .toolset
                .session_prompt(
                    json!({"message": "must not run"}),
                    CancellationToken::new(),
                    context,
                )
                .await
                .unwrap_err()
        };
        let ToolInvokeError::Recoverable(message) = error else {
            anyhow::bail!("{tool}: preflight recoverable error");
        };
        assert!(
            message.contains("Rejected before dispatch"),
            "{tool}: {message}"
        );
        assert_eq!(
            fixture.toolset.session_metadata.list().await?.len(),
            before,
            "{tool}: no child ID reserved"
        );
        assert!(
            fixture.js.get_stream("WORK_NOTIFY_local").await.is_err(),
            "{tool}: no child dispatched"
        );
    }
    Ok(())
}
