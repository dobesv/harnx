use super::*;
use harnx_toolset_server::result_limits::TextExcerpt;

fn excerpt<'a>(original: &'a str, text: &'a str) -> TextExcerpt<'a> {
    TextExcerpt {
        original,
        text,
        selection: Some("Selection omitted source content. "),
        continuation: Some("Use start_index=42 to continue."),
    }
}

#[tokio::test]
async fn nats_derived_preview_retains_original_without_window_coordinates() -> Result<()> {
    let broker = Broker::start().await?.expect("pinned nats-server required");
    let original = format!(
        "# Original\n{}\n## Outside selected window\nSUFFIX",
        "words\n".repeat(2000)
    );
    let window = &original[100..6000];
    let result = broker
        .limits(cap(1024))
        .preview_tool_excerpt(
            "fetch",
            excerpt(&original, window),
            Some("text/markdown"),
            Some(&session()),
        )
        .await;
    bounded(&result, 1024);
    let preview = first_text(&result);
    assert!(preview.contains("Selected presentation exceeded"));
    assert!(preview.contains("excerpt-local bytes"));
    assert!(!preview.contains("original not retained"));
    assert!(!preview.contains("\"byte_offset\""));
    assert!(!preview.contains("v3-"));
    assert!(!preview.contains("start_index=42"));
    let url = cid_in(preview);
    assert_eq!(
        broker.stored(&url).await?,
        (original.into_bytes(), "text/markdown".into())
    );
    Ok(())
}

#[tokio::test]
async fn nats_equal_original_preview_keeps_valid_structural_recovery() -> Result<()> {
    let broker = Broker::start().await?.expect("pinned nats-server required");
    let original = serde_json::to_string_pretty(&json!({"items": vec!["words"; 1000]}))?;
    let result = broker
        .limits(cap(2048))
        .preview_tool_excerpt(
            "fetch",
            TextExcerpt {
                original: &original,
                text: &original,
                selection: None,
                continuation: None,
            },
            Some("application/json"),
            Some(&session()),
        )
        .await;
    bounded(&result, 2048);
    let url = cid_in(first_text(&result));
    assert_eq!(broker.stored(&url).await?.0, original.as_bytes());
    #[cfg(feature = "structured-preview")]
    assert!(first_text(&result).contains("v3-"));
    let selected = broker.read(&url, json!({"select": "/items/999"})).await?;
    assert_eq!(selected["text"], "\"words\"");
    Ok(())
}

#[tokio::test]
async fn nats_selection_link_floor_is_bounded_truthful_and_does_not_claim_overflow() -> Result<()> {
    let broker = Broker::start().await?.expect("pinned nats-server required");
    let long_owner = SessionRef::new(
        Some(format!("tests/{}", "agent".repeat(500))),
        "Abc123".into(),
    )?;
    let policies = OutputPolicies::builder()
        .max_bytes(1024)
        .shape(ResultShape::Raw)
        .build()
        .unwrap();
    let result = broker
        .limits(policies)
        .preview_tool_excerpt(
            "fetch",
            excerpt("complete original suffix", "original"),
            Some("text/plain"),
            Some(&long_owner),
        )
        .await;
    bounded(&result, 1024);
    let preview = first_text(&result);
    assert!(preview.contains("Selection omitted source content."));
    assert!(preview.contains("Original retained in session attachments; reference does not fit."));
    assert!(!preview.contains("exceeded"));
    assert!(!preview.contains("cid:"));
    assert!(!preview.contains("attachment_read"));
    assert_eq!(broker.stored_count().await?, 1);
    // No identity is shortened to make a bogus link fit. The stored bytes
    // remain recoverable through the canonical full owner and digest.
    let cid = harnx_core::attachments::cid_for_data_url_with_session(
        &long_owner,
        &format!(
            "data:text/plain;base64,{}",
            STANDARD.encode("complete original suffix")
        ),
    );
    assert_eq!(
        broker.stored(&CidUrl::parse(&cid)?).await?.0,
        b"complete original suffix"
    );
    Ok(())
}

#[tokio::test]
async fn selection_notice_floor_without_retention_never_promises_a_reference() -> Result<()> {
    let long_notice = "Selected source content was omitted. ".repeat(100);
    for shape in [ResultShape::Auto, ResultShape::Raw] {
        let policies = OutputPolicies::builder()
            .max_bytes(1024)
            .shape(shape)
            .build()
            .unwrap();
        let result = limits(policies)
            .preview_tool_excerpt(
                "fetch",
                TextExcerpt {
                    selection: Some(&long_notice),
                    ..excerpt("original suffix", "original")
                },
                None,
                None,
            )
            .await;
        bounded(&result, 1024);
        let text = first_text(&result);
        assert!(text.contains("Original not retained."));
        assert!(!text.contains("exceeded"));
        assert!(!text.contains("cid:"));
        assert!(!text.contains("start_index"));
    }
    Ok(())
}

#[tokio::test]
async fn nats_derived_write_failure_reports_no_retention_not_a_fake_cid() -> Result<()> {
    let broker = Broker::start().await?.expect("pinned nats-server required");
    let limits = broker.limits(cap(1024));
    let first = limits
        .preview_tool_excerpt(
            "fetch",
            excerpt("first source suffix", "first"),
            None,
            Some(&session()),
        )
        .await;
    assert!(first_text(&first).contains("cid:"));
    broker.js.delete_stream("OBJ_harnx_attachments").await?;
    let result = limits
        .preview_tool_excerpt(
            "fetch",
            excerpt("different source suffix", "different"),
            None,
            Some(&session()),
        )
        .await;
    bounded(&result, 1024);
    not_error(&result);
    let preview = first_text(&result);
    assert!(preview.contains("original not retained"));
    assert!(preview.contains("start_index=42"));
    assert!(!preview.contains("cid:"));
    assert!(!preview.contains("exceeded"));
    Ok(())
}

#[tokio::test]
async fn derived_selection_fits_exact_serialized_cap_and_one_byte_over() -> Result<()> {
    let limits = limits(cap(1024));
    let original = "x".repeat(5000);
    let present = |text| TextExcerpt {
        original: &original,
        text,
        selection: Some("Selection omitted source content. "),
        continuation: None,
    };
    let base = limits
        .preview_tool_excerpt("fetch", present(""), None, None)
        .await;
    let room = 1024 - len(&base);
    let text = "x".repeat(room);
    let result = limits
        .preview_tool_excerpt("fetch", present(&text), None, None)
        .await;
    assert_eq!(len(&result), 1024);
    assert!(!first_text(&result).contains("exceeded"));
    let text = format!("{text}x");
    let result = limits
        .preview_tool_excerpt("fetch", present(&text), None, None)
        .await;
    bounded(&result, 1024);
    assert!(first_text(&result).contains("exceeded"));
    assert!(!first_text(&result).contains("start_index"));
    Ok(())
}
