use super::*;
use harnx_core::message::{Message, MessageContent, MessageRole};
use harnx_core::model::Model;
use harnx_core::session::ContextTokens;

fn headroom(threshold_tokens: usize, used_tokens: usize) -> Option<ContextHeadroom> {
    Some(ContextHeadroom {
        threshold_tokens,
        used_tokens,
    })
}

#[test]
fn the_default_is_32_kib_and_an_explicit_budget_is_kept_with_room_to_spare() {
    let default = HistoryBudget::resolve(None, None);
    assert_eq!(default.requested, 32_768);
    assert_eq!(default.applied, 32_768);
    assert_eq!(default.supplied, None);
    assert_eq!(default.report(), None);

    // 1M tokens of room: 25% of ~3.3 MB is far above 300 KiB.
    let explicit = HistoryBudget::resolve(Some(307_200), headroom(1_000_000, 0));
    assert_eq!(explicit.applied, 307_200);
    assert!(!explicit.clamped());
    assert_eq!(explicit.annotate(json!({"a": 1})), json!({"a": 1}));
}

#[test]
fn near_the_threshold_a_read_gets_a_quarter_of_the_room_left() {
    // 100k tokens of room is 330,000 bytes; a quarter of that is 82,500.
    let budget = HistoryBudget::resolve(Some(307_200), headroom(150_000, 50_000));
    assert_eq!(budget.applied, 82_500);
    assert!(budget.clamped());
    assert_eq!(
        budget.report(),
        Some(json!({"requested": 307_200, "applied": 82_500, "reason": "context_headroom"}))
    );
    assert_eq!(
        budget.annotate(json!({"events": []})),
        json!({"events": [], "budget": {"requested": 307_200, "applied": 82_500, "reason": "context_headroom"}})
    );
    // The clamp only ever lowers the budget.
    let small = HistoryBudget::resolve(Some(8_192), headroom(150_000, 50_000));
    assert_eq!(small.applied, 8_192);
    assert_eq!(small.report(), None);
}

#[test]
fn a_quarter_below_the_floor_is_raised_to_4_kib() {
    // 4,000 tokens of room: a quarter is 3,300 bytes, under the floor.
    let near = HistoryBudget::resolve(None, headroom(150_000, 146_000));
    assert_eq!(near.applied, HEADROOM_FLOOR_BYTES);
    assert_eq!(near.requested, 32_768);
    assert!(near.clamped());
    // Past the threshold there is no room at all.
    let past = HistoryBudget::resolve(Some(307_200), headroom(150_000, 400_000));
    assert_eq!(past.applied, 4_096);
    assert_eq!(past.supplied, Some(307_200));
}

#[test]
fn disabled_compaction_or_no_session_means_no_clamp() {
    let disabled = HistoryBudget::resolve(Some(307_200), headroom(0, 10_000_000));
    assert_eq!(disabled.applied, 307_200);
    let unknown = HistoryBudget::resolve(Some(307_200), None);
    assert_eq!(unknown.applied, 307_200);
}

#[test]
fn errors_say_to_narrow_a_clamped_read_and_to_raise_an_unclamped_one() {
    let clamped = HistoryBudget::resolve(None, headroom(150_000, 400_000));
    let message = clamped.too_small("one row", ReadKind::Entries);
    assert!(
        message.starts_with("one row does not fit the 4096 bytes"),
        "{message}"
    );
    assert!(message.contains("compaction threshold"), "{message}");
    assert!(message.contains("Narrow the read"), "{message}");
    assert!(message.contains("view=outline"), "{message}");
    assert!(message.contains("types/tool_name/text_regex"), "{message}");
    assert!(
        message.contains("view: \"body\", call_id and grep"),
        "{message}"
    );

    // Navigation rejects filters and previews, so it isn't told to use them.
    let message = clamped.too_small("one row", ReadKind::Navigation);
    assert!(message.contains("max_depth"), "{message}");
    assert!(
        message.contains("view: \"body\", call_id and grep"),
        "{message}"
    );
    for rejected in ["text_regex", "head_lines", "types"] {
        assert!(!message.contains(rejected), "{message}");
    }

    let plain = HistoryBudget::resolve(Some(1_024), None).too_small("one row", ReadKind::Entries);
    assert!(plain.contains("max_output_bytes 1024"), "{plain}");
    assert!(plain.contains("larger max_output_bytes"), "{plain}");
}

#[test]
fn only_a_request_above_the_floor_can_be_clamped() {
    assert!(!HistoryBudget::resolve(Some(4_096), None).clamp_can_lower());
    assert!(!HistoryBudget::resolve(Some(1_024), None).clamp_can_lower());
    assert!(HistoryBudget::resolve(Some(4_097), None).clamp_can_lower());
    assert!(HistoryBudget::resolve(None, None).clamp_can_lower());
}

#[test]
fn response_len_counts_the_text_block_and_the_script_copy() {
    let page = json!({"text": "a \"quoted\"\nline \\ slash"});
    let plain = crate::tool::session_json_output(page.clone(), false)
        .value
        .to_string();
    let script = crate::tool::session_json_output(page.clone(), true)
        .value
        .to_string();
    assert_eq!(response_len(&page, false), plain.len());
    assert_eq!(response_len(&page, true), script.len());
    assert!(response_len(&page, true) > response_len(&page, false) + page.to_string().len());
}

fn session_with(messages: &[&str], threshold: Option<usize>) -> Session {
    let mut session = Session {
        model: Model::new("test", "main"),
        compress_threshold: threshold,
        ..Default::default()
    };
    session.messages = messages
        .iter()
        .map(|text| Message::new(MessageRole::User, MessageContent::Text(text.to_string())))
        .collect();
    session
}

#[test]
fn headroom_uses_the_provider_count_recorded_for_the_sessions_model() {
    let mut session = session_with(&["hello", "world"], Some(150_000));
    let estimate = session.model().total_tokens(&session.messages);
    session.context_tokens = Some(ContextTokens {
        model: session.model().id(),
        session_model: session.model().id(),
        tokens: 120_000,
        message_estimate: estimate,
        request_estimate: 0,
    });
    let headroom = ContextHeadroom::of_session(&session, 999);
    assert_eq!(headroom.threshold_tokens, 150_000);
    assert_eq!(headroom.used_tokens, 120_000);

    // Messages added since the count are estimated on top of it.
    session.messages.push(Message::new(
        MessageRole::User,
        MessageContent::Text("x".repeat(3_300)),
    ));
    let grown = session.model().total_tokens(&session.messages) - estimate;
    let headroom = ContextHeadroom::of_session(&session, 999);
    assert_eq!(headroom.used_tokens, 120_000 + grown);

    // 30k tokens left: 99,000 bytes, a quarter is 24,750.
    let budget = HistoryBudget::resolve(
        Some(307_200),
        Some(ContextHeadroom {
            used_tokens: 120_000,
            ..headroom
        }),
    );
    assert_eq!(budget.applied, 24_750);
}

#[test]
fn headroom_falls_back_to_the_message_estimate() {
    let text = "y".repeat(33_000);
    let mut session = session_with(&[&text], None);
    let estimate = session.model().total_tokens(&session.messages);
    assert!(estimate >= 10_000, "{estimate}");

    // No provider count yet: the default threshold and the estimate.
    let headroom = ContextHeadroom::of_session(&session, 150_000);
    assert_eq!(headroom.threshold_tokens, 150_000);
    assert_eq!(headroom.used_tokens, estimate);

    // A fallback model answered under this session's model: compaction
    // keeps that count, so the clamp does too. 149,000 plus the estimate is
    // past the threshold, leaving only the floor.
    let fallback = ContextTokens {
        model: "test:fallback".to_string(),
        session_model: session.model().id(),
        tokens: 149_000,
        message_estimate: 0,
        request_estimate: 0,
    };
    session.context_tokens = Some(fallback.clone());
    let headroom = ContextHeadroom::of_session(&session, 150_000);
    assert_eq!(headroom.used_tokens, 149_000 + estimate);
    assert_eq!(
        HistoryBudget::resolve(Some(65_536), Some(headroom)).applied,
        HEADROOM_FLOOR_BYTES
    );

    // A count captured under another configured model (the session switched
    // models since) is stale: back to the estimate.
    session.context_tokens = Some(ContextTokens {
        model: session.model().id(),
        session_model: "test:previous".to_string(),
        ..fallback
    });
    let headroom = ContextHeadroom::of_session(&session, 150_000);
    assert_eq!(headroom.used_tokens, estimate);

    // A session threshold of 0 disables compaction and the clamp.
    session.compress_threshold = Some(0);
    let headroom = ContextHeadroom::of_session(&session, 150_000);
    assert_eq!(headroom.threshold_tokens, 0);
    // Nothing is measured once compaction is off.
    assert_eq!(headroom.used_tokens, 0);
    assert_eq!(
        HistoryBudget::resolve(Some(307_200), Some(headroom)).applied,
        307_200
    );
}

/// While a fallback's round runs, the room left is measured to the fallback's
/// threshold, since it gets the next request.
#[test]
fn headroom_uses_the_window_of_the_model_running_the_round() {
    let mut session = session_with(&["hello"], None);
    assert_eq!(
        ContextHeadroom::of_session(&session, 150_000).threshold_tokens,
        150_000
    );
    let mut fallback = Model::new("test", "fallback");
    fallback.data_mut().max_input_tokens = Some(20_000);
    session.executing_tool_round = Some(harnx_core::session::ExecutingToolRound {
        seq: 1,
        call_ids: vec![],
        model: fallback,
    });
    assert_eq!(
        ContextHeadroom::of_session(&session, 150_000).threshold_tokens,
        18_000
    );
}
