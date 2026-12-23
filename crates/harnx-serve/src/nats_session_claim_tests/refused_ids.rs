//! Prompts to session IDs the runtime's `SessionRef` refuses, on the paths the
//! deferred claim doesn't cover: a record that already exists, creation with
//! access rules off, and, under rules, a missing ID asked for over SSE or by
//! an admin.

use super::*;

const REFUSED: &str = "bad.id1";

/// The prompt was answered with the reason the ID is refused.
async fn assert_names_allowed_characters(response: reqwest::Response) -> Result<()> {
    let status = response.status();
    let body = response.text().await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body.contains("A-Za-z0-9_-"), "{body}");
    assert!(body.contains(REFUSED), "{body}");
    Ok(())
}

#[tokio::test]
async fn prompts_to_an_existing_refused_id_fail_with_the_reason() -> Result<()> {
    let Some(f) = claim_fixture(false).await? else {
        return Ok(());
    };
    // Written straight to the store, as an earlier release would have.
    create_metadata(&f, REFUSED, "alice").await?;
    for user in ["alice", "root"] {
        assert_names_allowed_characters(rpc_prompt(&f, REFUSED, user, "hello").send().await?)
            .await?;
        assert_names_allowed_characters(sse_prompt(&f, REFUSED, user, "hello").send().await?)
            .await?;
    }
    assert_eq!(owner(&f, REFUSED).await?, Some("alice".into()));
    Ok(())
}

#[tokio::test]
async fn without_rules_a_prompt_to_a_refused_id_creates_nothing() -> Result<()> {
    let Some(f) = start_claim_fixture(false, "", None).await? else {
        return Ok(());
    };
    assert_names_allowed_characters(rpc_prompt(&f, REFUSED, "alice", "hello").send().await?)
        .await?;
    assert_nothing_claimed(&f, REFUSED).await?;
    assert_names_allowed_characters(sse_prompt(&f, REFUSED, "alice", "hello").send().await?)
        .await?;
    assert_nothing_claimed(&f, REFUSED).await
}

/// Under rules a missing refused ID stays behind the guard's 404 on both
/// transports, for a prompt-scope caller and for admins, with and without
/// that scope. Admin scope reaches other owners' records, not an ID that has
/// none and can't be claimed.
#[tokio::test]
async fn a_missing_refused_id_stays_hidden_over_sse_and_from_admins() -> Result<()> {
    let Some(f) = claim_fixture(false).await? else {
        return Ok(());
    };
    for user in ["alice", "root", "admin"] {
        for (transport, prompt) in [
            (
                "rpc",
                rpc_prompt as fn(&ClaimFixture, &str, &str, &str) -> RequestBuilder,
            ),
            ("sse", sse_prompt),
        ] {
            let response = prompt(&f, REFUSED, user, "hello").send().await?;
            let baseline = prompt(&f, &padded_twin(REFUSED), user, "hello")
                .send()
                .await?;
            assert_guard_404(response, baseline)
                .await
                .with_context(|| format!("{transport} as {user}"))?;
            assert_nothing_claimed(&f, REFUSED).await?;
            assert_no_actor(&f, REFUSED);
        }
    }
    Ok(())
}
