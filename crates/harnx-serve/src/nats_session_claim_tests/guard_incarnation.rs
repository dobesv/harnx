//! G1: a request the guard authorized for one incarnation of a session must
//! not reach a later one. The session is deleted and recreated for another
//! owner while the request is parked between the guard and its actor
//! attach; the original caller gets a retryable 503 and neither sees nor
//! writes the new owner's session. `warm` first caches an actor for the old
//! incarnation, so both the retire-and-retry path and the fresh-actor
//! guard-to-read race are covered.

use super::*;

const SECRET: &str = "bob private challenge";

/// Delete `id` and recreate it for bob, with a pending approval whose
/// summary is bob's private state.
async fn recreate_for_bob(f: &ClaimFixture, id: &str) -> Result<()> {
    let key = session_key(f, id);
    f.store.purge_session_prefix(&key.storage_key()).await?;
    let log = NatsSessionLog::for_agent(f.jetstream.clone(), AGENT, id).with_replicas(1);
    // A metadata-only session has no stream yet; absence is fine.
    let _ = f
        .jetstream
        .delete_stream(stream_name_for_session(log.storage_key()))
        .await;
    create_metadata(f, id, "bob").await?;
    log.append_event_async(
        &harnx_core::session::SessionLogEntry::HitlApprovalRequested {
            tool_call_id: "bob-approval".into(),
            summary: SECRET.into(),
            fence_token: 1,
        },
    )
    .await?;
    Ok(())
}

fn session_get(f: &ClaimFixture, id: &str, user: &str) -> RequestBuilder {
    rpc(f, id, user, "session/get", json!({}))
}

/// Alice owns `id`; with `warm`, her actor for that incarnation is cached.
async fn alice_session(f: &ClaimFixture, id: &str, warm: bool) -> Result<()> {
    create_metadata(f, id, "alice").await?;
    if warm {
        let response = session_get(f, id, "alice").send().await?;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(f.server.session_registry.has_session(&session_key(f, id)));
    }
    Ok(())
}

async fn assert_unavailable(response: reqwest::Response, context: &str) -> Result<()> {
    assert_eq!(
        response.status(),
        StatusCode::SERVICE_UNAVAILABLE,
        "{context}"
    );
    let body = response.text().await?;
    assert!(!body.contains(SECRET), "{context}: {body}");
    Ok(())
}

/// After the race the session is bob's: alice's retry is re-guarded to the
/// guard 404, and bob still sees his own state.
async fn assert_bob_keeps_session(f: &ClaimFixture, id: &str) -> Result<()> {
    assert_eq!(owner(f, id).await?, Some("bob".into()));
    let retry = session_get(f, id, "alice").send().await?;
    assert_eq!(retry.status(), StatusCode::NOT_FOUND);
    let bob = session_get(f, id, "bob").send().await?;
    assert_eq!(bob.status(), StatusCode::OK);
    let body = bob.text().await?;
    assert!(body.contains(SECRET), "{body}");
    Ok(())
}

async fn session_get_after_recreation(warm: bool) -> Result<()> {
    let Some(f) = claim_fixture(false).await? else {
        return Ok(());
    };
    let id = format!("g1-get-{warm}");
    alice_session(&f, &id, warm).await?;
    let response = parked_claim(
        &f.server.session_guard_gate,
        session_get(&f, &id, "alice"),
        recreate_for_bob(&f, &id),
    )
    .await?;
    assert_unavailable(response, &format!("session/get warm={warm}")).await?;
    assert_bob_keeps_session(&f, &id).await
}

async fn sse_prompt_after_recreation(warm: bool) -> Result<()> {
    let Some(f) = claim_fixture(false).await? else {
        return Ok(());
    };
    let id = format!("g1-sse-{warm}");
    alice_session(&f, &id, warm).await?;
    let response = parked_claim(
        &f.server.session_guard_gate,
        sse_prompt(&f, &id, "alice", "from alice"),
        recreate_for_bob(&f, &id),
    )
    .await?;
    assert_unavailable(response, &format!("SSE prompt warm={warm}")).await?;
    let transcript = transcript_json(&f, &id).await?;
    assert!(
        !transcript.contains("from alice"),
        "alice's prompt must not reach bob's session: {transcript}"
    );
    assert_bob_keeps_session(&f, &id).await
}

#[tokio::test]
async fn session_get_after_recreation_for_other_owner_is_unavailable() -> Result<()> {
    session_get_after_recreation(false).await
}

#[tokio::test]
async fn session_get_on_cached_actor_after_recreation_for_other_owner_is_unavailable() -> Result<()>
{
    session_get_after_recreation(true).await
}

#[tokio::test]
async fn sse_prompt_after_recreation_for_other_owner_is_unavailable() -> Result<()> {
    sse_prompt_after_recreation(false).await
}

#[tokio::test]
async fn sse_prompt_on_cached_actor_after_recreation_for_other_owner_is_unavailable() -> Result<()>
{
    sse_prompt_after_recreation(true).await
}

/// Same-owner recreation: the parked request is still refused once, since
/// its authorization named the old incarnation, and the client's retry is
/// re-guarded against the new one and succeeds.
#[tokio::test]
async fn sse_prompt_after_same_owner_recreation_succeeds_on_retry() -> Result<()> {
    let Some(f) = claim_fixture(false).await? else {
        return Ok(());
    };
    let id = "g1-same-owner";
    alice_session(&f, id, true).await?;
    let response = parked_claim(
        &f.server.session_guard_gate,
        sse_prompt(&f, id, "alice", "first try"),
        async {
            f.store
                .purge_session_prefix(&session_key(&f, id).storage_key())
                .await?;
            create_metadata(&f, id, "alice").await
        },
    )
    .await?;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let retry = sse_prompt(&f, id, "alice", "second try").send().await?;
    assert_eq!(retry.status(), StatusCode::OK);
    // The stream stays open while the run goes on; the admitted prompt in
    // the transcript is the evidence, not the stream's end.
    let deadline = Instant::now() + Duration::from_secs(20);
    let transcript = loop {
        let transcript = transcript_json(&f, id).await.unwrap_or_default();
        if transcript.contains("second try") || Instant::now() > deadline {
            break transcript;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    drop(retry);
    assert!(transcript.contains("second try"), "{transcript}");
    assert!(!transcript.contains("first try"), "{transcript}");
    Ok(())
}
