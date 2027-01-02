// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use harnx_core::event::{AgentSource, ContentBlock, ModelEvent, SubAgentProgressStatus, ToolKind};
use harnx_core::interaction::InteractionResponse;
use harnx_core::message::{ImageUrl, MessageContent, MessageContentPart, MessageRole};
use harnx_core::runtime_note::{
    context_size_note_id, new_hook_context_message_id, new_runtime_note_message_id,
    new_turn_resume_message_id,
};
use harnx_core::timing_identity::TIMING_MESSAGE_ID_PREFIX;
use harnx_core::tool::ToolCall;
use serde_json::json;

const VIEW: View<'static> = View {
    own_prefix: SLACK_PROMPT_PREFIX,
    session_url: None,
    prompt_from: None,
};

fn message(role: MessageRole, content: MessageContent) -> SessionLogEntry {
    SessionLogEntry::Message {
        id: Some("0b5f7c1e".to_owned()),
        role,
        content,
        timestamp: None,
        fence_token: None,
    }
}

fn prompt(id: Option<&str>, fence_token: Option<u64>) -> SessionLogEntry {
    SessionLogEntry::Message {
        id: id.map(str::to_owned),
        role: MessageRole::User,
        content: MessageContent::Text("Hi".to_owned()),
        timestamp: None,
        fence_token,
    }
}

fn text(text: &str) -> MessageContent {
    MessageContent::Text(text.to_owned())
}

fn text_and_image(texts: &[&str]) -> MessageContent {
    let texts = texts.iter().map(|text| MessageContentPart::Text {
        text: (*text).to_owned(),
    });
    let image = MessageContentPart::ImageUrl {
        image_url: ImageUrl {
            url: "cid:1".to_owned(),
        },
    };
    MessageContent::Array(texts.chain([image]).collect())
}

fn tool_calls(text: &str) -> SessionLogEntry {
    SessionLogEntry::ToolCalls {
        text: text.to_owned(),
        thought: Some("Hmm.".to_owned()),
        calls: vec![ToolCall::new(
            "look".to_owned(),
            json!({}),
            Some("c1".to_owned()),
            None,
        )],
        timestamp: None,
        fence_token: Some(1),
    }
}

fn approval() -> SessionLogEntry {
    SessionLogEntry::HitlApprovalRequested {
        tool_call_id: "c1".to_owned(),
        summary: "look".to_owned(),
        fence_token: 1,
    }
}

fn calls(text: &str) -> Output<'static> {
    let call = ToolCall::new("look".into(), json!({}), Some("c1".into()), None);
    Output::Calls {
        text: text.to_owned(),
        calls: vec![call],
    }
}

fn settle(text: &str) -> Output<'static> {
    Output::Settle(text.to_owned())
}

fn shown(text: &str) -> Output<'static> {
    Output::Text(text.to_owned())
}

#[test]
fn replies_settle_the_passage() {
    let reply = message(MessageRole::Assistant, text("Hello"));
    assert_eq!(render_entry(&reply, &VIEW), settle("Hello"));
    assert_eq!(
        render_entry(&tool_calls("Let me look."), &VIEW),
        calls("Let me look.")
    );
}

/// The passage has to end here too: an earlier try may have streamed text into it.
#[test]
fn replies_without_text_settle_the_passage_with_nothing() {
    let empty = message(MessageRole::Assistant, text(""));
    assert_eq!(render_entry(&empty, &VIEW), settle(""));
    assert_eq!(render_entry(&tool_calls(""), &VIEW), calls(""));
}

#[test]
fn a_reply_in_parts_settles_with_its_text() {
    let reply = message(MessageRole::Assistant, text_and_image(&["One", "Two"]));
    assert_eq!(render_entry(&reply, &VIEW), settle("One\n\nTwo"));
}

#[test]
fn prompts_from_slack_are_not_shown_again() {
    assert_eq!(
        render_entry(&prompt(Some("slack-D1-1-2"), None), &VIEW),
        Output::Nothing
    );
}

#[test]
fn rows_no_person_sent_are_not_shown() {
    let ids = [
        new_runtime_note_message_id(),
        new_hook_context_message_id(),
        context_size_note_id("1", 2),
        format!("{TIMING_MESSAGE_ID_PREFIX}abc"),
        new_turn_resume_message_id(),
    ];
    for id in &ids {
        assert_eq!(
            render_entry(&prompt(Some(id), None), &VIEW),
            Output::Nothing,
            "{id}"
        );
    }
    assert_eq!(render_entry(&prompt(None, None), &VIEW), Output::Nothing);
    assert_eq!(
        render_entry(&prompt(Some("0b5f7c1e"), Some(7)), &VIEW),
        Output::Nothing
    );
}

#[test]
fn prompts_from_other_clients_are_quoted() {
    let entry = message(MessageRole::User, text("One\n\nTwo\n"));
    let quote = "> *From another client:* One\n> \n> Two";
    assert_eq!(render_entry(&entry, &VIEW), shown(quote));
}

#[test]
fn a_long_prompt_is_cut_after_500_characters() {
    let whole = "\u{e9}".repeat(500);
    let entry = message(MessageRole::User, text(&whole));
    let quote = format!("> *From another client:* {whole}");
    assert_eq!(render_entry(&entry, &VIEW), shown(&quote));

    let entry = message(MessageRole::User, text(&format!("{whole}\u{e9}")));
    assert_eq!(
        render_entry(&entry, &VIEW),
        shown(&format!("{quote}\u{2026}"))
    );
}

#[test]
fn a_prompt_in_parts_is_quoted_with_its_text() {
    let entry = message(MessageRole::User, text_and_image(&["See this"]));
    assert_eq!(
        render_entry(&entry, &VIEW),
        shown("> *From another client:* See this")
    );
    let entry = message(MessageRole::User, text_and_image(&[]));
    assert_eq!(render_entry(&entry, &VIEW), Output::Nothing);
}

#[test]
fn the_prompt_of_a_hand_off_names_its_agent() {
    let view = View {
        prompt_from: Some("helper"),
        ..VIEW
    };
    assert_eq!(
        render_entry(&prompt(Some("0b5f7c1e"), None), &view),
        shown("> *From helper:* Hi")
    );
}

#[test]
fn errors_are_shown_on_one_line() {
    let entry = SessionLogEntry::Error {
        message: "model failed:\n\n  no credit".to_owned(),
        fence_token: 1,
        timestamp: None,
    };
    assert_eq!(
        render_entry(&entry, &VIEW),
        shown("_(error: model failed: no credit)_")
    );
}

#[test]
fn a_long_error_is_cut_and_stays_in_italics() {
    let error = |message: &str| {
        let entry = SessionLogEntry::Error {
            message: message.to_owned(),
            fence_token: 1,
            timestamp: None,
        };
        let Output::Text(text) = render_entry(&entry, &VIEW) else {
            panic!("an error is shown");
        };
        shown(&text)
    };
    let whole = "\u{e9}".repeat(500);
    assert_eq!(error(&whole), shown(&format!("_(error: {whole})_")));
    assert_eq!(
        error(&format!("{whole}\u{e9}")),
        shown(&format!("_(error: {whole}\u{2026})_"))
    );
    assert_eq!(
        error("no _such_ max_tokens in a\\_b"),
        shown("_(error: no \\_such\\_ max\\_tokens in a\\\\\\_b)_")
    );
}

#[test]
fn a_question_in_the_session_is_announced() {
    let question = SessionLogEntry::InteractionRequested {
        tool_round_seq: 1,
        tool_call_id: "c1".to_owned(),
        interaction_id: "i1".to_owned(),
        producer: "p".to_owned(),
        step_path: vec![],
        key: "k".to_owned(),
        kind: "confirm".to_owned(),
        payload: json!({}),
        summary: "Go on?".to_owned(),
        chain_version: "1".to_owned(),
        checkpoint: "c".to_owned(),
        fence_token: 1,
    };
    let linked = View {
        session_url: Some("https://harnx.example/s/1"),
        ..VIEW
    };
    for entry in [approval(), question] {
        let waiting = "_Waiting for an answer in the session._";
        assert_eq!(render_entry(&entry, &VIEW), shown(waiting));
        let with_link = format!("{waiting} [Open the session](https://harnx.example/s/1)");
        assert_eq!(render_entry(&entry, &linked), shown(&with_link));
    }
}

#[test]
fn a_hand_off_names_the_new_session() {
    let entry = SessionLogEntry::HandoffCommitted {
        target_agent: "coder".to_owned(),
        target_session_id: "s2".to_owned(),
        handoff_tool_call_id: Some("call-1".to_owned()),
    };
    let handed_off = Output::HandedOff {
        agent: "coder".to_owned(),
        session_id: "s2".to_owned(),
    };
    assert_eq!(render_entry(&entry, &VIEW), handed_off);
}

#[test]
fn the_end_of_a_turn_ends_the_reply() {
    let end = SessionLogEntry::TurnEnd {
        through_seq: 1,
        fence_token: 1,
        timestamp: None,
        usage: None,
        context_tokens: None,
    };
    let cancel = SessionLogEntry::cancel_request("x".to_owned(), "tui".to_owned());
    assert_eq!(render_entry(&end, &VIEW), Output::EndReply);
    assert_eq!(render_entry(&cancel, &VIEW), Output::EndReply);
}

#[test]
fn a_question_makes_the_turn_wait_until_it_is_answered() {
    let ready = SessionLogEntry::SuspensionReady {
        tool_round_seq: 1,
        pending: vec!["i1".to_owned()],
        fence_token: 1,
    };
    let response = SessionLogEntry::InteractionResponse {
        request_seq: 2,
        interaction_id: "i1".to_owned(),
        tool_call_id: "c1".to_owned(),
        response: InteractionResponse {
            action: "approve".to_owned(),
            data: Default::default(),
            note: None,
        },
        fence_token: 1,
    };
    assert_eq!(render_entry(&ready, &VIEW), Output::Waits(true));
    assert_eq!(render_entry(&response, &VIEW), Output::Waits(false));
    assert_eq!(
        render_entry(&SessionLogEntry::Clear, &VIEW),
        Output::Cleared
    );
}

#[test]
fn other_entries_add_nothing() {
    let entries = [
        message(MessageRole::System, text("You are helper.")),
        SessionLogEntry::SubAgentStarted {
            agent: "coder".to_owned(),
            session_id: "s2".to_owned(),
            invocation_id: None,
            tool_call_id: None,
            started_at: None,
        },
        SessionLogEntry::Compress {
            prompt: "Summary".to_owned(),
        },
        SessionLogEntry::Unknown,
    ];
    for entry in &entries {
        assert_eq!(render_entry(entry, &VIEW), Output::Nothing, "{entry:?}");
    }
}

fn blocks() -> Vec<ContentBlock> {
    let image = ContentBlock::Image {
        data: vec![1],
        mime: "image/png".to_owned(),
    };
    vec![
        ContentBlock::Text("Hel".to_owned()),
        image,
        ContentBlock::Text("lo".to_owned()),
    ]
}

#[test]
fn only_the_agents_own_answer_is_live_text() {
    let chunk = AgentEvent::Model(ModelEvent::MessageChunk { blocks: blocks() });
    assert_eq!(live_text(&chunk).as_deref(), Some("Hello"));

    let thought = AgentEvent::Model(ModelEvent::ThoughtChunk { blocks: blocks() });
    assert_eq!(live_text(&thought), None);
    let source = AgentSource {
        agent: "coder".to_owned(),
        ..AgentSource::default()
    };
    assert_eq!(live_text(&AgentEvent::sub_agent(source, chunk)), None);
    // Its text comes with the entry.
    let last = AgentEvent::Model(ModelEvent::Final {
        output: "Hello".to_owned(),
        usage: Default::default(),
    });
    assert_eq!(live_text(&last), None);
}

#[test]
fn a_chunk_without_text_is_no_live_text() {
    let chunk = AgentEvent::Model(ModelEvent::MessageChunk { blocks: vec![] });
    assert_eq!(live_text(&chunk), None);
}

fn progress() -> SubAgentProgress {
    SubAgentProgress {
        invocation_id: "i1".to_owned(),
        agent: "coder".to_owned(),
        session_id: "s2".to_owned(),
        status: SubAgentProgressStatus::Running,
        elapsed_ms: 0,
        usage: Default::default(),
        tool_call_count: 0,
        title: None,
        tool_call_id: None,
        pending_interaction: None,
    }
}

#[test]
fn a_sub_agent_has_a_row_but_its_tools_have_none() {
    let within = |event| AgentEvent::sub_agent(AgentSource::default(), event);
    let report = || AgentEvent::Turn(TurnEvent::SubAgentProgress(progress()));
    for event in [report(), within(report())] {
        assert_eq!(live_row(&event), Some(LiveRow::Child(&progress())));
    }
    let started = || {
        AgentEvent::Tool(ToolEvent::Started {
            id: "c1".to_owned(),
            name: "look".to_owned(),
            input: json!({}),
            kind: ToolKind::Other,
            markdown: Some("Look around".to_owned()),
            locations: vec![],
            coalesce_key: None,
        })
    };
    let expected = LiveRow::Started {
        id: "c1",
        summary: Some("Look around"),
    };
    assert_eq!(live_row(&started()), Some(expected));
    assert_eq!(live_row(&within(started())), None);
}
