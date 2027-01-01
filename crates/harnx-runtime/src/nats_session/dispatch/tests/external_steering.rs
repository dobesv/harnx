//! An external prompt that joined a turn which ended before the prompt was
//! appended moves to a live turn or its own, as an inherited one does.

use super::*;
use crate::nats_session::prompt_append::LateSteeringRefusal;
use crate::nats_session::steering::SteeringFault;

async fn external(f: &Fixture, session: &str) -> Result<NatsSession> {
    Ok(f.session(session, "external")
        .await?
        .with_external_admission()
        .with_steering_admission())
}

async fn binding(session: &NatsSession) -> Result<Option<String>> {
    session
        .metadata_store
        .prompt_admission_binding(session.storage_key(), "external")
        .await
}

/// A session whose turn ended after the prompt joined it and before the prompt was appended.
async fn left_on_an_ended_turn(f: &Fixture, id: &str) -> Result<NatsSession> {
    let session = f.session(id, "original").await?;
    session
        .append_dispatch_content(text("original work"))
        .await?;
    session
        .metadata_store
        .bind_prompt_admission(session.storage_key(), "external", "original")
        .await?;
    end_invocation_turn(f, &session, "original").await?;
    Ok(session)
}

#[tokio::test]
async fn an_external_prompt_survives_the_end_of_its_turn_in_one_call() -> Result<()> {
    let f = Fixture::new().await?;
    for (fault, content, invocation) in [
        (SteeringFault::SteeredTurnEnds, "mine", "external"),
        (
            SteeringFault::SteeredCompetingDeliveryEndsTurn,
            "competing steering",
            "original",
        ),
    ] {
        let id = format!("external-{fault:?}");
        let session = f.session(&id, "original").await?;
        session
            .append_dispatch_content(text("original work"))
            .await?;
        let steering = external(&f, &id).await?;
        let delivered = steering
            .append_user_content_inner(text("mine"), fault.into())
            .await?;
        assert_eq!(delivered.execution_id(), Some(invocation));
        let replay = steering.append_user_content(text("again")).await?;
        assert_eq!(replay, delivered);
        let entries = session.load_durable_entries().await?;
        assert_eq!(user_messages(&entries, "external"), [&text(content)]);
    }
    Ok(())
}

/// The first send was refused after it joined the turn. The binding it left doesn't stop the same
/// submission id from being sent again.
#[tokio::test]
async fn a_submission_id_left_on_an_ended_turn_can_be_sent_again() -> Result<()> {
    let f = Fixture::new().await?;
    let session = left_on_an_ended_turn(&f, "submission").await?;
    let frontend = f
        .session("submission", "unused")
        .await?
        .with_external_admission();
    let send = || frontend.append_user_content_with_id(text("typed"), "external".into());
    let sent = send().await?;
    assert_eq!(sent.execution_id(), Some("external"));
    assert_eq!(send().await?, sent);
    let entries = session.load_durable_entries().await?;
    assert_eq!(user_messages(&entries, "external"), [&text("typed")]);
    Ok(())
}

/// Only a caller that steers may join a turn, so only it may leave one for another.
#[tokio::test]
async fn a_caller_that_does_not_steer_stays_refused() -> Result<()> {
    let f = Fixture::new().await?;
    let session = left_on_an_ended_turn(&f, "no-steering").await?;
    let caller = f
        .session("no-steering", "external")
        .await?
        .with_external_admission();
    let refused = caller.append_user_content(text("typed")).await.unwrap_err();
    assert!(
        refused.downcast_ref::<LateSteeringRefusal>().is_some(),
        "{refused:#}"
    );
    assert_eq!(binding(&session).await?.as_deref(), Some("original"));
    let entries = session.load_durable_entries().await?;
    assert!(user_messages(&entries, "external").is_empty());
    Ok(())
}

#[tokio::test]
async fn a_prompt_refused_by_a_fixed_turn_lands_once_that_ended() -> Result<()> {
    let f = Fixture::new().await?;
    let session = f.session("after-fixed", "original").await?;
    fixed_admission_head(&session, &f).await?;
    let steering = external(&f, "after-fixed").await?;
    assert!(steering.enqueue_text("feedback").await.is_err());
    assert_eq!(binding(&session).await?.unwrap(), "fixed-invocation");
    // Still running: the prompt stays where it is.
    assert!(steering.enqueue_text("feedback").await.is_err());
    assert_eq!(binding(&session).await?.unwrap(), "fixed-invocation");

    let ticket = session
        .metadata_store
        .admission(session.storage_key(), "fixed-invocation")
        .await?
        .and_then(|admission| admission.fixed_ticket)
        .context("the head has a ticket")?;
    session.close_fixed_admission(&ticket).await?;
    steering.enqueue_text("feedback").await?;
    let entries = session.load_durable_entries().await?;
    assert_eq!(user_messages(&entries, "external"), [&text("feedback")]);
    Ok(())
}

/// Another entry took the place the ticket's prompt had to have. Only the
/// ticket's owner may decide what happens to that prompt.
#[tokio::test]
async fn the_prompt_of_a_fixed_ticket_is_not_moved() -> Result<()> {
    let f = Fixture::new().await?;
    let session = f.session("own-ticket", "original").await?;
    fixed_admission_head(&session, &f).await?;
    session
        .metadata_store
        .bind_prompt_admission(session.storage_key(), "fixed-prompt", "fixed-invocation")
        .await?;
    NatsSessionLog::new_with_replicas(f.js.clone(), session.storage_key(), 1)
        .append_event_async(&SessionLogEntry::cancel_request(
            "other".into(),
            "test".into(),
        ))
        .await?;
    let steering = f
        .session("own-ticket", "fixed-prompt")
        .await?
        .with_external_admission()
        .with_steering_admission();
    assert!(steering.enqueue_text("not through here").await.is_err());
    let bound = session
        .metadata_store
        .prompt_admission_binding(session.storage_key(), "fixed-prompt")
        .await?;
    assert_eq!(bound.as_deref(), Some("fixed-invocation"));
    let entries = session.load_durable_entries().await?;
    assert!(user_messages(&entries, "fixed-prompt").is_empty());
    Ok(())
}

/// A known gap, see `replay_prompt_admission`: another prompt used up the turn that the prompt had
/// reserved for itself. It must at least not get in twice or into a turn that ended.
#[tokio::test]
async fn a_prompt_whose_own_turn_ran_without_it_stays_refused() -> Result<()> {
    let f = Fixture::new().await?;
    let session = f.session("used-up", "original").await?;
    let steering = external(&f, "used-up").await?;
    // The delivery is cut off here, before it appends.
    steering
        .admit_prompt("external", true, Some(&text("feedback")))
        .await?;
    let other = f.session("used-up", "other").await?;
    let other = other.with_external_admission().with_steering_admission();
    let joined = other.append_user_content(text("other work")).await?;
    assert_eq!(joined.execution_id(), Some("external"));
    end_invocation_turn(&f, &session, "external").await?;
    for _ in 0..2 {
        let refused = steering.enqueue_text("feedback").await.err();
        let refused = refused.context("the prompt got in; update the docs that say it doesn't")?;
        assert!(refused.downcast_ref::<LateSteeringRefusal>().is_some());
    }
    let entries = session.load_durable_entries().await?;
    assert!(user_messages(&entries, "external").is_empty());
    Ok(())
}
