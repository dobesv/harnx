mod accounting;

use super::{assert_parity, fixture::*};
use anyhow::Result;
use harnx_core::{session::SessionLogEntry, tool::ToolCall};
use harnx_runtime::{
    nats_session_log::stream_name_for_session,
    observer_replay::{EntryKind, EntrySource},
};

#[tokio::test]
async fn nats_observer_replay_missing_references_and_recreation_fail_closed() -> Result<()> {
    let fixture = Fixture::new().await?;
    fixture
        .append(&[
            user("one"),
            edit(1, 1, &[user("replacement")]),
            user("three"),
        ])
        .await?;
    let plan = fixture.plan().await?;
    fixture.stream().await?.delete_message(2).await?;
    assert!(plan
        .reader()
        .read_descriptor(&plan.effective()[0])
        .await
        .unwrap_err()
        .to_string()
        .contains("missing"));
    // Same logical/physical positions in a new stream must not satisfy old refs.
    fixture
        .js
        .delete_stream(stream_name_for_session(&fixture.metadata.storage_key()))
        .await?;
    fixture
        .append(&[user("replacement generation"), user("same sequence")])
        .await?;
    assert!(plan.reader().read(EntrySource::Raw(2)).await.is_err());
    Ok(())
}

#[tokio::test]
async fn nats_observer_replay_cache_single_record_eviction_and_stable_ids() -> Result<()> {
    let fixture = Fixture::new().await?;
    fixture
        .append(&[
            user("original"),
            edit(1, 1, &[user("first"), user("second")]),
            SessionLogEntry::ToolCalls {
                text: "tool prose".into(),
                thought: None,
                calls: vec![ToolCall {
                    id: None,
                    name: "tool".into(),
                    arguments: serde_json::json!({"large": "arguments"}),
                    thought_signature: None,
                    reasoning_provenance: None,
                }],
                timestamp: None,
                fence_token: None,
            },
            SessionLogEntry::cancel_request("cancel".into(), "test".into()),
        ])
        .await?;
    let plan = assert_parity(&fixture).await?;
    let copy = plan.clone();
    let rediscovered = fixture.plan().await?;
    assert_eq!(
        plan.raw(),
        rediscovered.raw(),
        "same pinned cut reuses generated IDs across discovery passes"
    );
    assert_eq!(plan.effective(), rediscovered.effective());
    let mut reader = plan.reader();
    for _ in 0..3 {
        for (descriptor, copied) in plan.effective().iter().zip(copy.effective()) {
            assert_eq!(descriptor.generated, copied.generated);
            reader.read_descriptor(descriptor).await?;
            assert_eq!(reader.cached_record_count(), 1);
        }
    }
    assert_ne!(
        plan.effective()[0].generated.message,
        plan.effective()[1].generated.message
    );
    let calls = plan
        .effective()
        .iter()
        .find(|entry| matches!(entry.kind, EntryKind::ToolCalls { .. }))
        .unwrap();
    assert_eq!(
        calls.generated.tool_results.len(),
        1,
        "reserve one stable missing-result ID per call"
    );
    reader.clear();
    assert_eq!(reader.cached_record_count(), 0);
    // A cached validated edit can serve sibling ordinals with no second retained
    // raw record. After eviction, a lost source cannot become a shortened view.
    reader.read_descriptor(&plan.effective()[0]).await?;
    fixture.stream().await?.delete_message(2).await?;
    reader.read_descriptor(&plan.effective()[1]).await?;
    reader.clear();
    assert!(reader.read_descriptor(&plan.effective()[1]).await.is_err());
    Ok(())
}

fn payload_fixture(text: &str) -> Vec<SessionLogEntry> {
    vec![
        user(text),
        compress(text),
        SessionLogEntry::ToolCalls {
            text: text.into(),
            thought: Some(text.into()),
            calls: vec![ToolCall {
                id: Some("call".into()),
                name: "tool".into(),
                arguments: serde_json::json!({"body": text}),
                thought_signature: None,
                reasoning_provenance: None,
            }],
            timestamp: None,
            fence_token: None,
        },
        edit(1, 1, &[user(text), compress(text)]),
        SessionLogEntry::Error {
            message: text.into(),
            fence_token: 1,
            timestamp: None,
        },
        SessionLogEntry::HitlApprovalRequested {
            tool_call_id: "call".into(),
            summary: text.into(),
            fence_token: 1,
        },
        SessionLogEntry::SurfaceAction {
            surface_id: "surface".into(),
            publish_seq: 3,
            action: "act".into(),
            data: serde_json::json!({"body": text}),
            note: Some(text.into()),
            user_message: Some(text.into()),
            visibility: "note".into(),
            note_text: Some(text.into()),
            fence_token: 1,
        },
    ]
}

#[tokio::test]
async fn nats_observer_replay_metadata_size_independent_of_historical_payload_bytes() -> Result<()>
{
    let small = Fixture::new().await?;
    small
        .append(&payload_fixture("small_payload_sentinel"))
        .await?;
    let small_plan = small.plan().await?;
    let small_bytes = serde_json::to_vec(small_plan.metadata())?;
    let large = Fixture::new().await?;
    let payload = "large_payload_sentinel".repeat(20_000);
    large.append(&payload_fixture(&payload)).await?;
    let large_plan = large.plan().await?;
    let large_bytes = serde_json::to_vec(large_plan.metadata())?;
    assert_eq!(
        small_bytes.len(),
        large_bytes.len(),
        "retained metadata changes with row/identity count, not text/JSON/YAML bytes"
    );
    for forbidden in ["small_payload_sentinel", "large_payload_sentinel"] {
        assert!(!String::from_utf8_lossy(&small_bytes).contains(forbidden));
        assert!(!String::from_utf8_lossy(&large_bytes).contains(forbidden));
    }
    assert!(small_bytes.len() < 20_000);
    assert!(small_plan.metadata_bytes() > 0);
    assert_eq!(small_plan.metadata_bytes(), large_plan.metadata_bytes());
    assert!(small_plan.control_identity_bytes() > 0);
    assert_eq!(
        small_plan.control_identity_bytes(),
        large_plan.control_identity_bytes()
    );
    let small_projection = harnx_runtime::observer_replay::ProjectionPlan::prepare(
        std::sync::Arc::new(small_plan),
        true,
        false,
    )
    .await?;
    let large_projection = harnx_runtime::observer_replay::ProjectionPlan::prepare(
        std::sync::Arc::new(large_plan),
        true,
        false,
    )
    .await?;
    assert!(small_projection.metadata_bytes() > 0);
    assert_eq!(
        small_projection.metadata_bytes(),
        large_projection.metadata_bytes()
    );
    eprintln!("real NATS observer metadata proof: {} retained JSON bytes for equal identity/row counts with {}-byte payload fields; no payload sentinel retained", large_bytes.len(), payload.len());
    Ok(())
}

#[tokio::test]
async fn nats_observer_replay_lost_reference_between_discovery_and_archive_pass() -> Result<()> {
    use anyhow::Context;
    use futures_util::StreamExt;
    use harnx_runtime::observer_replay::ReplayPlan;
    let fixture = Fixture::configured(true).await?;
    fixture
        .append(&[user("archive source"), compress("marker")])
        .await?;
    let client = fixture.js.client();
    let mut requests = client.subscribe("replay.get").await?;
    fixture.js.query_account().await?;
    let cut = fixture.cut().await?;
    let discover = ReplayPlan::discover(cut);
    tokio::pin!(discover);
    let mut first_reads = 0;
    let error = loop {
        tokio::select! {
            result = &mut discover => break result.err().context("reference loss must invalidate archive discovery")?,
            request = requests.next() => {
                let request = request.context("intercept ended")?;
                let args: serde_json::Value = serde_json::from_slice(&request.payload)?;
                if args["seq"] == 1 {
                    first_reads += 1;
                    if first_reads == 2 { fixture.stream().await?.delete_message(1).await?; }
                }
                let answer = client.request("replay.passthrough", request.payload).await?;
                client.publish(request.reply.context("raw read missing reply")?, answer.payload).await?;
            }
        }
    };
    assert_eq!(
        first_reads, 2,
        "deletion occurred in second pass, not initial hole discovery"
    );
    assert!(error
        .to_string()
        .contains("referenced archive prefix changed"));
    Ok(())
}
