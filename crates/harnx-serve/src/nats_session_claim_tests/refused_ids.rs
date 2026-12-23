//! Prompts to session IDs the runtime's `SessionRef` refuses, on the paths the
//! deferred claim doesn't cover: a record that already exists, and creation
//! with access rules off.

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
