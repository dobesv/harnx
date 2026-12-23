//! Exercise storage and fallback branches through the real backend append.
use super::*;
use anyhow::Context;
use base64::Engine;
use harnx_core::{
    attachments::cid_for_data_url_with_session, cid_url::SessionRef, session::ToolOutput,
};
use harnx_toolset_server::reply_limits::{
    full_size_error_message, minimal_size_error_message, short_size_error_message,
};

const BUDGET: usize = 64 * 1024 - 1024;

fn output(id: &str, bytes: usize) -> ToolOutput {
    ToolOutput {
        user_surfaces: Vec::new(),
        id: Some(id.into()),
        name: "fallback_tool".into(),
        output: json!({"out": "x".repeat(bytes)}),
        markdown: None,
        content: Vec::new(),
        switch_agent: None,
        coalesce_key: None,
    }
}

fn entry(results: Vec<ToolOutput>) -> SessionLogEntry {
    SessionLogEntry::ToolResults {
        handoff_selection: None,
        results,
        timestamp: None,
    }
}

fn size(entry: &SessionLogEntry) -> usize {
    harnx_runtime::nats_session_log::serialize_entry(entry)
        .unwrap()
        .len()
}

fn with_error(original: &ToolOutput, message: String) -> ToolOutput {
    let mut result = original.clone();
    result.output = json!({"is_error": true, "error": message});
    result
}

fn retained_url(owner: &SessionRef, original: &ToolOutput) -> String {
    let data = format!(
        "data:application/json;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(serde_json::to_vec(original).unwrap())
    );
    cid_for_data_url_with_session(owner, &data)
}

/// A seeded session on a broker whose payload ceiling is [`BUDGET`] plus headroom.
struct SmallBrokerSession {
    js: async_nats::jetstream::Context,
    backend: NatsSessionLogBackend,
    log: NatsSessionLog,
    // Declared last so the broker outlives the clients above.
    _server: common::NatsServerHandle,
}

impl SmallBrokerSession {
    /// `None` when no broker is available to test against.
    async fn start(session_id: &str) -> Result<Option<Self>> {
        require_nextest();
        let Some(server) = common::spawn_configured_nats_server("max_payload: 65536\n").await?
        else {
            return Ok(None);
        };
        let js = local_test_nats(server.url()).await?;
        let (store, _) = seed_session_metadata(&js, session_id).await?;
        let key = storage_key(session_id);
        Ok(Some(Self {
            backend: NatsSessionLogBackend::new(js.clone(), key.clone(), 1)
                .with_metadata_store(Some(store)),
            log: NatsSessionLog::new_with_replicas(js.clone(), key, 1),
            js,
            _server: server,
        }))
    }

    /// Append through the real backend and read back what it stored.
    async fn append(&self, entry: &SessionLogEntry) -> Result<SessionLogEntry> {
        let seq = self.backend.append_event(entry).await?;
        self.log
            .load_events_async()
            .await?
            .into_iter()
            .find_map(|(n, entry)| (n == seq).then_some(entry))
            .context("appended entry")
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retention_failure_still_appends_an_honest_size_error() -> Result<()> {
    let Some(session) = SmallBrokerSession::start("retention-failure").await? else {
        return Ok(());
    };
    harnx_blob_store::create_or_open_attachments_bucket(&session.js, 1).await?;
    let stream = session.js.get_stream("OBJ_harnx_attachments").await?;
    let mut sealed = stream.cached_info().config.clone();
    sealed.sealed = true;
    session.js.update_stream(sealed).await?;
    let original = output("call", 70_000);
    let actual = session.append(&entry(vec![original.clone()])).await?;
    let expected = entry(vec![with_error(
        &original,
        full_size_error_message(serde_json::to_vec(&original)?.len(), None),
    )]);
    assert_eq!(actual, expected);
    assert!(size(&actual) <= BUDGET);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_reference_cannot_expand_a_boundary_output() -> Result<()> {
    let Some(session) = SmallBrokerSession::start("boundary").await? else {
        return Ok(());
    };
    let owner = SessionRef::new(None, "boundary".into())?;
    let original = (0..512)
        .map(|n| output("boundary", n))
        .find(|original| {
            let original_size = size(&entry(vec![original.clone()]));
            let lower = with_error(original, full_size_error_message(0, None));
            let actual = with_error(
                original,
                full_size_error_message(
                    serde_json::to_vec(original).unwrap().len(),
                    Some(&retained_url(&owner, original)),
                ),
            );
            size(&entry(vec![lower])) < original_size && size(&entry(vec![actual])) > original_size
        })
        .context("boundary smaller than its retained replacement")?;
    let mut padding = output("p", 0);
    let len = size(&entry(vec![original.clone(), padding.clone()]));
    padding.id = Some("p".repeat(BUDGET + 1 - len + 1));
    let input = entry(vec![original.clone(), padding.clone()]);
    assert_eq!(size(&input), BUDGET + 1);
    let url = retained_url(&owner, &original);
    let expected = entry(vec![
        with_error(&original, short_size_error_message(&url)),
        padding,
    ]);
    assert!(size(&expected) <= BUDGET);
    let actual = session.append(&input).await?;
    assert_eq!(
        actual, expected,
        "reject the expanding full error, but still try its shorter fallback"
    );
    Ok(())
}

async fn retained_fallback(minimal: bool) -> Result<()> {
    let Some(session) = SmallBrokerSession::start("fallback").await? else {
        return Ok(());
    };
    let owner = SessionRef::new(None, "fallback".into())?;
    let mut original = output("p", 4096);
    // Spend the budget on immutable identity, leaving room only for the desired
    // message. CID length is fixed even though padding changes its hash.
    let url = retained_url(&owner, &original);
    let message = if minimal {
        minimal_size_error_message(true)
    } else {
        short_size_error_message(&url)
    };
    let len = size(&entry(vec![with_error(&original, message)]));
    original.id = Some("p".repeat(BUDGET - len + 1));
    let url = retained_url(&owner, &original);
    let message = if minimal {
        minimal_size_error_message(true)
    } else {
        short_size_error_message(&url)
    };
    let expected = entry(vec![with_error(&original, message)]);
    assert_eq!(size(&expected), BUDGET);
    assert!(
        size(&entry(vec![with_error(
            &original,
            full_size_error_message(serde_json::to_vec(&original)?.len(), Some(&url))
        )])) > BUDGET
    );
    if minimal {
        assert!(
            size(&entry(vec![with_error(
                &original,
                short_size_error_message(&url)
            )])) > BUDGET
        );
    }
    let actual = session.append(&entry(vec![original.clone()])).await?;
    assert_eq!(actual, expected);
    let (bytes, _) = harnx_runtime::nats_attachments::get_session_attachment(&session.js, 1, &url)
        .await?
        .context("original retained even when its URL does not fit")?;
    assert_eq!(serde_json::from_slice::<ToolOutput>(&bytes)?, original);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_pass_two_keeps_a_readable_reference() -> Result<()> {
    retained_fallback(false).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_last_resort_keeps_an_honest_retention_claim() -> Result<()> {
    retained_fallback(true).await
}

/// A result as the engine records it: images copied into `content`, their
/// payloads redacted in `output`.
fn with_extracted_images(mut result: ToolOutput) -> Result<ToolOutput> {
    result.content = harnx_engine::media::extract_image_parts(&result.output)?;
    harnx_engine::media::redact_image_data(&mut result.output);
    Ok(result)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_original_leaves_out_user_only_images() -> Result<()> {
    let Some(session) = SmallBrokerSession::start("user-images").await? else {
        return Ok(());
    };
    let owner = SessionRef::new(None, "user-images".into())?;
    let image = |data: &str, audience: &str| {
        json!({"type": "image", "data": data, "mimeType": "image/png",
               "annotations": {"audience": [audience]}})
    };
    let text = json!({"type": "text", "text": "x".repeat(70_000)});
    let (first, last) = (
        image("Zmlyc3Q=", "assistant"),
        image("bGFzdA==", "assistant"),
    );
    let mut original = output("call", 0);
    original.output = json!({"content": [text.clone(), first.clone(), image("cHJpdmF0ZQ==", "user"), last.clone()]});
    let mut visible = output("call", 0);
    visible.output = json!({"content": [text, first, last]});
    let (original, visible) = (
        with_extracted_images(original)?,
        with_extracted_images(visible)?,
    );
    assert_eq!((original.content.len(), visible.content.len()), (3, 2));

    session.append(&entry(vec![original])).await?;

    let url = retained_url(&owner, &visible);
    let retained =
        harnx_runtime::nats_attachments::get_session_attachment(&session.js, 1, &url).await?;
    assert!(
        retained.is_some(),
        "both forms of the user-only image are dropped, and only that image"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_original_leaves_out_user_only_data() -> Result<()> {
    let Some(session) = SmallBrokerSession::start("user-only").await? else {
        return Ok(());
    };
    let owner = SessionRef::new(None, "user-only".into())?;
    let mut visible = output("call", 0);
    visible.output = json!({"content": [{"type": "text", "text": "x".repeat(70_000)}]});
    let mut original = visible.clone();
    original.user_surfaces = vec![json!({"createSurface": {"surfaceId": "SURFACE_SENTINEL"}})];
    original.markdown = Some("MARKDOWN_SENTINEL".into());
    original.output["content"]
        .as_array_mut()
        .context("content blocks")?
        .push(json!({
            "type": "text",
            "text": "BLOCK_SENTINEL",
            "annotations": {"audience": ["user"]},
        }));
    let actual = session.append(&entry(vec![original.clone()])).await?;

    let url = retained_url(&owner, &visible);
    let mut degraded = with_error(
        &original,
        full_size_error_message(serde_json::to_vec(&original)?.len(), Some(&url)),
    );
    degraded.markdown = None;
    assert_eq!(
        actual,
        entry(vec![degraded]),
        "the log entry keeps the surfaces for frontends"
    );
    let (bytes, _) = harnx_runtime::nats_attachments::get_session_attachment(&session.js, 1, &url)
        .await?
        .context("model-visible original retained")?;
    assert_eq!(serde_json::from_slice::<ToolOutput>(&bytes)?, visible);
    Ok(())
}
