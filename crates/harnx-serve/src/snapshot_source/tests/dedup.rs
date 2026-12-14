use super::*;
use crate::ag_ui_sync::wire_message_id;
use harnx_core::message::MessageRole;

#[tokio::test]
async fn nats_contains_message_id_matches_persisted_and_generated_cut_ids() -> Result<()> {
    let mut fixture = Fixture::new(&[
        message(
            Some("persisted-user"),
            MessageRole::User,
            "persisted prompt",
        ),
        message(None, MessageRole::User, "legacy prompt without ID"),
    ])
    .await?;
    let source = fixture.source(false).await?;
    let hydrated = events(source.hydration_stream(
        SnapshotFeatures::default(),
        None,
        None,
        OutputBudget::default(),
    ))
    .await?;
    let snapshot = hydrated
        .iter()
        .find(|event| event["type"] == "MESSAGES_SNAPSHOT")
        .unwrap();
    let rows = snapshot["messages"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    let persisted = wire_message_id("persisted-user");
    let generated = rows[1]["id"].as_str().unwrap().parse().unwrap();
    assert_eq!(rows[0]["id"], persisted.to_string());
    assert_eq!(rows[1]["role"], "user");
    assert_ne!(persisted, generated);

    assert!(source.contains_message_id(&persisted).await?);
    assert!(source.contains_message_id(&generated).await?);
    let unused_generated = wire_message_id(&source.projection.entries()[0].generated.message);
    assert_ne!(persisted, unused_generated);
    assert!(
        !source.contains_message_id(&unused_generated).await?,
        "candidate metadata is insufficient when the projected row uses its persisted ID"
    );
    assert!(
        !source
            .contains_message_id(&wire_message_id("absent-user"))
            .await?
    );
    // Membership must use the same generated ID on later passes through this cut.
    assert!(source.contains_message_id(&generated).await?);
    Ok(())
}

#[tokio::test]
async fn nats_contains_message_id_propagates_matching_group_refetch_failure() -> Result<()> {
    let mut fixture = Fixture::legacy(&[message(
        Some("persisted-user"),
        MessageRole::User,
        "durable prompt",
    )])
    .await?;
    let source = fixture.source(false).await?;
    let id = wire_message_id("persisted-user");
    assert!(source.contains_message_id(&id).await?);
    fixture.delete(1).await?;
    assert!(
        source.contains_message_id(&id).await.is_err(),
        "descriptor match must refetch and confirm the projected row, not hide source loss"
    );
    Ok(())
}
