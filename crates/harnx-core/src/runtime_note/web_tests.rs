use super::*;
use crate::{
    message::MessageRole,
    timing_identity::{MilestoneCoverage, TimingReceipt},
};

fn receipt(coverage: u32) -> String {
    TimingReceipt::new(
        "2026-11-13T06:00:00Z".parse().unwrap(),
        "inv".into(),
        MilestoneCoverage::from_bits(coverage),
        2,
    )
    .to_json()
}

#[test]
fn original_identity_and_role_control_web_classification() {
    let timing = format!("[Runtime note] ⏱ v1 {}", receipt(1));
    let prose = "[Runtime note] Started sub-agent 'agent' in session child.";
    for (id, text, expected) in [
        (Some("runtime-note-v1-reserved"), prose, true),
        (Some("timing-v1-reserved"), "malformed", true),
        (Some("runtime-note-v1-future"), "secret\nraw", true),
        (Some("a4fb155d-7cb5-4487-8de4-b2769b4970ae"), prose, false),
        (
            Some("a4fb155d-7cb5-4487-8de4-b2769b4970ae"),
            timing.as_str(),
            false,
        ),
        (Some("hook-context-v1-hook"), timing.as_str(), false),
        (None, timing.as_str(), true),
        (None, "[Runtime note] ⏱ v1 {broken}", false),
        (None, prose, false),
        (None, "private ordinary prose", false),
    ] {
        let content = crate::message::MessageContent::Text(text.into());
        assert_eq!(
            is_display_runtime_note(id, &MessageRole::User, &content),
            expected,
            "{id:?}"
        );
        for role in [
            MessageRole::Assistant,
            MessageRole::System,
            MessageRole::Tool,
        ] {
            assert!(!is_display_runtime_note(id, &role, &content));
        }
    }
}

#[test]
fn known_web_summaries_share_legacy_format_without_unknown_fallback() {
    let timing = format!(
        "[Runtime note] ⏱ v1 {} | elapsed: 5m, remaining: 55m, budget: 1h | secret guidance",
        receipt(3)
    );
    for text in [
        timing.as_str(),
        "[Runtime note] Started sub-agent 'pantheon/plato' in session child-direct.",
        "[Runtime note] The user interrupted this turn. Incomplete tool calls above were cancelled.",
        "[Runtime note] Earlier conversation summary:\n\nsecret summary",
        "[Runtime note] Context size: about 190,000 tokens in use, past 1× the 180,000-token notice threshold.\nprivate guidance",
    ] {
        assert!(known_summary(text).is_some());
        assert_eq!(known_summary(text), compact_display(text));
    }
    for text in [
        "secret unknown first line\nmore secret",
        "[Runtime note] secret unknown first line\nmore secret",
        "[Runtime note] Started sub-agent 'secret malformed",
        "[Runtime note] Started sub-agent '' in session .",
        "[Runtime note] Started sub-agent 'agent\nsecret' in session child.",
        "[Runtime note] Context size: about secret tokens in use, past 1× the 180,000-token notice threshold.",
        "[Runtime note] ⏱ v1 {secret malformed} | elapsed: 5m",
    ] {
        assert_eq!(known_summary(text), None, "{text}");
    }
    // Existing CLI/TUI fallback still exposes its historical first-line form.
    assert_eq!(
        compact_display("[Runtime note] secret unknown\nbody").as_deref(),
        Some("secret unknown")
    );
}

#[test]
fn every_receipt_only_coverage_is_generic_even_with_percentage_thresholds() {
    for coverage in 0..16 {
        let line = format!("[Runtime note] ⏱ v1 {}", receipt(coverage));
        assert!(crate::timing_identity::is_timing_notice(&line));
        assert_eq!(known_summary(&line), None);
        assert_eq!(
            known_summary(&format!("{line} | start: 2026-11-13T06:00:00Z")),
            None
        );
        assert_eq!(known_summary(&format!("{line} | elapsed: secret")), None);
        assert_eq!(known_summary(&format!("{line} | elapsed: ")), None);
        assert_eq!(known_summary(&format!("{line} | remaining: 5m")), None);
        let with_context = format!("{line} | elapsed: 5m");
        assert_eq!(known_summary(&with_context), compact_display(&with_context));
        if coverage & 14 != 0 {
            // Legacy behavior deliberately preserved: coverage alone can label a threshold.
            assert!(crate::timing_identity::compact_timing_display(&line).is_some());
        }
    }
}

#[test]
fn core_known_and_legacy_labels_are_not_web_capped() {
    let agent = "雪🦀e\u{301}".repeat(60);
    let text = format!("[Runtime note] Started sub-agent '{agent}' in session child.");
    let expected = format!("Sub-agent '{agent}' started (session child)");
    assert!(expected.chars().count() > 120);
    assert_eq!(known_summary(&text).as_deref(), Some(expected.as_str()));
    assert_eq!(compact_display(&text).as_deref(), Some(expected.as_str()));
}
