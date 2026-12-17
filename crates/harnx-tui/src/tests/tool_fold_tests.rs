//! Render-time folding of consecutive same-key tool calls (issue #3483).
//! `app.transcript` keeps every call; the folded run shows the latest
//! member's row with ` ×N` and that member's owned rows.

use super::*;
use harnx_core::event::{ToolKind, ToolStatus};
use harnx_core::message::{Message, MessageContent, MessageContentToolCalls, MessageRole};
use std::collections::HashMap;

const WAIT: &str = "pantheon_session_wait";

fn started(id: &str, key: Option<&str>) -> AgentEvent {
    AgentEvent::Tool(ToolEvent::Started {
        id: id.to_string(),
        name: WAIT.to_string(),
        kind: ToolKind::Other,
        markdown: Some(format!("@ pantheon/metis [ayLYlw00] wait {id}")),
        input: serde_json::json!({}),
        locations: vec![],
        coalesce_key: key.map(str::to_string),
    })
}

fn completed(id: &str) -> AgentEvent {
    AgentEvent::Tool(ToolEvent::Completed {
        id: id.to_string(),
        output: serde_json::json!({ "status": "pending" }),
        markdown: Some(format!("result of {id}")),
    })
}

fn assistant(text: &str) -> AgentEvent {
    AgentEvent::Model(harnx_core::event::ModelEvent::MessageChunk {
        blocks: vec![harnx_core::event::ContentBlock::Text(text.to_string())],
    })
}

async fn harness() -> TuiTestHarness {
    let mut harness = TuiTestHarness::with_size(70, 16).await;
    harness.tui().clear_transcript();
    harness
}

async fn send(harness: &mut TuiTestHarness, events: Vec<AgentEvent>) {
    for event in events {
        harness.tui().render_agent_event(event).await;
    }
}

fn screen(harness: &mut TuiTestHarness) -> String {
    harness.render();
    normalize_screen(&harness.screen_contents())
}

/// Three settled waits on one key, as `(started, completed)` pairs.
fn three_waits() -> Vec<AgentEvent> {
    ["w1", "w2", "w3"]
        .into_iter()
        .flat_map(|id| [started(id, Some("k")), completed(id)])
        .collect()
}

#[tokio::test]
async fn same_key_waits_fold_into_one_row() {
    let mut h = harness().await;
    send(&mut h, three_waits()).await;
    let screen = screen(&mut h);
    assert!(screen.contains("×3"), "{screen}");
    assert!(screen.contains("result of w3"), "{screen}");
    assert!(!screen.contains("result of w1"), "{screen}");
    assert_eq!(h.tui().app.transcript.len(), 6, "transcript is unmodified");
    insta::assert_snapshot!("tool_fold_three_waits", screen);
}

#[tokio::test]
async fn assistant_text_splits_runs() {
    let mut h = harness().await;
    send(
        &mut h,
        vec![
            started("w1", Some("k")),
            completed("w1"),
            assistant("still waiting"),
            started("w2", Some("k")),
            completed("w2"),
            started("w3", Some("k")),
            completed("w3"),
        ],
    )
    .await;
    let screen = screen(&mut h);
    assert!(screen.contains("result of w1"), "{screen}");
    assert!(screen.contains("×2"), "{screen}");
    insta::assert_snapshot!("tool_fold_text_split", screen);
}

#[tokio::test]
async fn runtime_note_splits_runs() {
    let mut h = harness().await;
    send(&mut h, vec![started("w1", Some("k")), completed("w1")]).await;
    h.tui().app.transcript.push(TranscriptItem::RuntimeNote {
        text: "[Runtime note] context size".into(),
        compact: "runtime note: context size".into(),
        seq: None,
        timestamp: None,
    });
    send(&mut h, vec![started("w2", Some("k")), completed("w2")]).await;
    let screen = screen(&mut h);
    assert!(!screen.contains('×'), "{screen}");
    insta::assert_snapshot!("tool_fold_runtime_note_split", screen);
}

#[tokio::test]
async fn reasoning_does_not_split_runs() {
    let mut h = harness().await;
    send(&mut h, vec![started("w1", Some("k")), completed("w1")]).await;
    h.tui()
        .app
        .transcript
        .push(TranscriptItem::ThoughtText("keep waiting".into()));
    send(&mut h, vec![started("w2", Some("k")), completed("w2")]).await;
    let screen = screen(&mut h);
    assert!(screen.contains("×2"), "{screen}");
    insta::assert_snapshot!("tool_fold_reasoning_no_split", screen);
}

#[tokio::test]
async fn latest_members_sub_agent_row_still_renders() {
    let mut h = harness().await;
    for id in ["w1", "w2"] {
        send(&mut h, vec![started(id, Some("k")), completed(id)]).await;
        h.tui()
            .app
            .transcript
            .push(TranscriptItem::SubAgentSession {
                key: crate::types::MonitoredSessionKey {
                    cluster: "local".into(),
                    agent: "metis".into(),
                    session_id: format!("child{id}"),
                },
                status: crate::types::SubAgentStatus::Completed,
                invocation_id: None,
                progress: None,
                tool_call_id: Some(id.into()),
            });
    }
    let screen = screen(&mut h);
    assert!(screen.contains("×2"), "{screen}");
    assert!(screen.contains("childw2"), "{screen}");
    assert!(!screen.contains("childw1"), "{screen}");
}

#[tokio::test]
async fn alternating_keys_do_not_fold() {
    let mut h = harness().await;
    send(
        &mut h,
        vec![
            started("x1", Some("x")),
            completed("x1"),
            started("y1", Some("y")),
            completed("y1"),
            started("x2", Some("x")),
            completed("x2"),
        ],
    )
    .await;
    let screen = screen(&mut h);
    assert!(!screen.contains('×'), "{screen}");
    insta::assert_snapshot!("tool_fold_alternating", screen);
}

#[tokio::test]
async fn live_run_shows_latest_status_running_then_settled() {
    let mut h = harness().await;
    send(
        &mut h,
        vec![
            started("w1", Some("k")),
            completed("w1"),
            started("w2", Some("k")),
        ],
    )
    .await;
    let running = screen(&mut h);
    assert!(running.contains("×2"), "{running}");
    assert!(!running.contains("result of w1"), "{running}");
    // A running row has a ticking timer; only check its structure.
    send(&mut h, vec![completed("w2")]).await;
    let settled = screen(&mut h);
    assert!(settled.contains("×2"), "{settled}");
    assert!(settled.contains("result of w2"), "{settled}");
    insta::assert_snapshot!("tool_fold_live_settled", settled);
}

#[tokio::test]
async fn mixed_key_parallel_keeps_late_result_with_its_call() {
    let mut h = harness().await;
    send(
        &mut h,
        vec![
            started("a", Some("x")),
            started("b", Some("y")),
            completed("a"),
            completed("b"),
            started("c", Some("y")),
            completed("c"),
        ],
    )
    .await;
    let screen = screen(&mut h);
    assert!(screen.contains("result of a"), "{screen}");
    assert!(!screen.contains("result of b"), "{screen}");
    assert!(screen.contains("result of c"), "{screen}");
    assert!(screen.contains("×2"), "{screen}");
    insta::assert_snapshot!("tool_fold_mixed_key_parallel", screen);
}

#[tokio::test]
async fn same_key_out_of_order_results_stay_with_their_calls() {
    let mut h = harness().await;
    send(
        &mut h,
        vec![
            started("w1", Some("k")),
            started("w2", Some("k")),
            completed("w2"),
            completed("w1"),
        ],
    )
    .await;
    let screen = screen(&mut h);
    assert!(screen.contains("result of w2"), "{screen}");
    assert!(!screen.contains("result of w1"), "{screen}");
    insta::assert_snapshot!("tool_fold_same_key_out_of_order", screen);
}

#[tokio::test]
async fn refusal_between_waits_splits_runs() {
    let mut h = harness().await;
    send(&mut h, vec![started("w1", Some("k")), completed("w1")]).await;
    send(
        &mut h,
        vec![AgentEvent::Tool(ToolEvent::Blocked {
            id: "r1".into(),
            name: WAIT.into(),
            input: serde_json::Value::Null,
            reason: "denied".into(),
        })],
    )
    .await;
    send(&mut h, vec![started("w2", Some("k")), completed("w2")]).await;
    let screen = screen(&mut h);
    assert!(!screen.contains('×'), "{screen}");
    assert!(screen.contains("result of w1"), "{screen}");
    insta::assert_snapshot!("tool_fold_refusal_split", screen);
}

fn history_result(id: &str, key: &str) -> harnx_core::tool::ToolResult {
    let call = harnx_core::tool::ToolCall::new(
        WAIT.into(),
        serde_json::json!({}),
        Some(id.to_string()),
        None,
    );
    let mut result = harnx_core::tool::ToolResult::new(
        call,
        serde_json::json!({ "status": format!("waited {id}") }),
    );
    result.coalesce_key = Some(key.to_string());
    result
}

fn history_items(results: Vec<harnx_core::tool::ToolResult>) -> Vec<TranscriptItem> {
    let messages = vec![Message::new(
        MessageRole::Tool,
        MessageContent::ToolCalls(MessageContentToolCalls::new(results, String::new(), None)),
    )];
    crate::lifecycle::messages_to_transcript_items_for_cluster(&messages, &HashMap::new(), None)
}

#[tokio::test]
async fn history_folds_like_live() {
    let mut h = harness().await;
    let items = history_items(vec![
        history_result("a", "x"),
        history_result("b", "y"),
        history_result("c", "y"),
    ]);
    h.tui().app.transcript.extend(items);
    let screen = screen(&mut h);
    assert!(screen.contains("waited a"), "{screen}");
    assert!(!screen.contains("waited b"), "{screen}");
    assert!(screen.contains("waited c"), "{screen}");
    assert!(screen.contains("×2"), "{screen}");
    insta::assert_snapshot!("tool_fold_history_mixed_key", screen);
}

/// A settled run whose members carry different seqs, focused on the folded
/// row. Returns the harness and the folded row's index.
async fn browsing_run() -> (TuiTestHarness, usize) {
    let mut h = harness().await;
    h.tui().app.transcript.push(TranscriptItem::UserText {
        text: "go".into(),
        seq: Some(1),
        timestamp: None,
    });
    for (n, id) in ["w1", "w2", "w3"].into_iter().enumerate() {
        h.tui().app.transcript.push(TranscriptItem::ToolCall {
            tool_name: WAIT.into(),
            body: None,
            seq: Some(2 + n * 2),
            timestamp: None,
            id: Some(id.into()),
            start_anchor: std::time::Instant::now(),
            final_elapsed_ms: Some(0),
            rendered_cache: None,
            title: None,
            status: Some(ToolStatus::Completed),
            kind: None,
            locations: vec![],
            usage: None,
            coalesce_key: Some("k".into()),
        });
        h.tui()
            .app
            .transcript
            .push(TranscriptItem::ToolResultMarkdown {
                text: format!("result of {id}"),
                full_detail: None,
                subagent_reply_owner: None,
                tool_call_id: Some(id.into()),
                rendered_cache: None,
            });
    }
    h.tui().app.transcript.push(TranscriptItem::AssistantText {
        text: "done".into(),
        seq: Some(8),
        timestamp: None,
        rendered_cache: None,
    });
    let folded = 5;
    h.tui().app.transcript_browsing = true;
    h.tui().app.transcript_focus = Some(folded);
    (h, folded)
}

async fn press(h: &mut TuiTestHarness, code: KeyCode) {
    h.tui()
        .handle_key(KeyEvent::new(code, KeyModifiers::NONE))
        .await
        .unwrap();
}

#[tokio::test]
async fn keyboard_navigation_skips_hidden_members() {
    let (mut h, folded) = browsing_run().await;
    press(&mut h, KeyCode::Up).await;
    assert_eq!(
        h.tui().app.transcript_focus,
        Some(0),
        "Up skips earlier members"
    );
    press(&mut h, KeyCode::Down).await;
    assert_eq!(h.tui().app.transcript_focus, Some(folded));
    press(&mut h, KeyCode::Down).await;
    assert_eq!(h.tui().app.transcript_focus, Some(7));

    h.tui().app.transcript_focus = Some(folded);
    let screen = screen(&mut h);
    // user, folded call, assistant: three navigable rows.
    assert!(screen.contains("Item 2 of 3"), "{screen}");
    assert!(screen.contains("×3"), "{screen}");
}

#[tokio::test]
async fn rewind_and_delete_target_the_latest_member() {
    let (mut h, _) = browsing_run().await;
    press(&mut h, KeyCode::Char('r')).await;
    let target = h.tui().current_transcript_action_target();
    assert_eq!(
        h.tui().app.modal,
        Some(crate::types::ModalState::ConfirmRewind {
            seq: 6,
            user_text: None,
            target,
        })
    );

    let (mut h, _) = browsing_run().await;
    press(&mut h, KeyCode::Char('d')).await;
    let target = h.tui().current_transcript_action_target();
    assert_eq!(
        h.tui().app.modal,
        Some(crate::types::ModalState::ConfirmDelete {
            from: 6,
            to: 6,
            target,
        })
    );
}

#[tokio::test]
async fn detail_view_lists_every_member_with_its_result() {
    let (mut h, _) = browsing_run().await;
    h.tui().open_detail_view_for_focused_item();
    assert!(h.tui().app.detail_view_open);
    let (blocks, _title) = crate::detail_view::detail_view_content(&h.tui().app);
    let text: String = blocks
        .iter()
        .flatten()
        .map(|line| {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
                + "\n"
        })
        .collect();
    for n in 1..=3 {
        assert!(text.contains(&format!("call {n} of 3")), "{text}");
        assert!(text.contains(&format!("result of w{n}")), "{text}");
    }
    let first = text.find("result of w1").unwrap();
    let last = text.find("result of w3").unwrap();
    assert!(first < last, "members in transcript order: {text}");
}

/// `ToolEvent::Failed` produces a failure row owned by its call, so failed
/// waits fold like any others. An unowned error row would split the run.
#[tokio::test]
async fn failed_calls_keep_their_failure_and_fold() {
    let mut h = harness().await;
    for id in ["w1", "w2"] {
        send(
            &mut h,
            vec![
                started(id, Some("k")),
                AgentEvent::Tool(ToolEvent::Failed {
                    id: id.into(),
                    error: format!("boom {id}"),
                }),
            ],
        )
        .await;
    }
    assert!(h.tui().app.transcript.iter().any(|item| matches!(
        item,
        TranscriptItem::ToolFailure { tool_call_id: Some(id), text } if id == "w2" && text.contains("boom w2")
    )));
    let screen = screen(&mut h);
    assert!(screen.contains("×2"), "{screen}");
    assert!(screen.contains("boom w2"), "{screen}");
    assert!(!screen.contains("boom w1"), "{screen}");
}

fn detail_text(h: &mut TuiTestHarness) -> String {
    let (blocks, _title) = crate::detail_view::detail_view_content(&h.tui().app);
    blocks
        .iter()
        .flatten()
        .map(|line| {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
                + "\n"
        })
        .collect()
}

/// A single failed call's detail view pairs the call with its failure.
#[tokio::test]
async fn single_call_detail_includes_its_failure() {
    let mut h = harness().await;
    send(
        &mut h,
        vec![
            started("w1", None),
            AgentEvent::Tool(ToolEvent::Failed {
                id: "w1".into(),
                error: "boom".into(),
            }),
        ],
    )
    .await;
    h.tui().app.transcript_browsing = true;
    h.tui().app.transcript_focus = Some(0);
    let text = detail_text(&mut h);
    assert!(text.contains("tool failed: boom"), "{text}");
}

/// Browsing focus on a call that a new same-key call folds away moves to
/// the folded row: highlight, footer count and detail view follow it.
#[tokio::test]
async fn focus_follows_a_run_that_grows_while_browsing() {
    let mut h = harness().await;
    send(&mut h, vec![started("w1", Some("k")), completed("w1")]).await;
    h.tui().app.transcript_browsing = true;
    h.tui().app.transcript_focus = Some(0);
    send(&mut h, vec![started("w2", Some("k")), completed("w2")]).await;
    let screen = screen(&mut h);
    assert_eq!(h.tui().app.transcript_focus, Some(2));
    assert!(screen.contains("Item 1 of 1"), "{screen}");
    let text = detail_text(&mut h);
    assert!(text.contains("call 2 of 2"), "{text}");
}

/// A key pressed before the next frame acts on the folded row, not the
/// hidden member.
#[tokio::test]
async fn keys_after_a_run_grows_act_on_the_folded_row() {
    let (mut h, folded) = browsing_run().await;
    h.tui().app.transcript_focus = Some(1);
    press(&mut h, KeyCode::Char('r')).await;
    let target = h.tui().current_transcript_action_target();
    assert_eq!(h.tui().app.transcript_focus, Some(folded));
    assert_eq!(
        h.tui().app.modal,
        Some(crate::types::ModalState::ConfirmRewind {
            seq: 6,
            user_text: None,
            target,
        })
    );
}

/// A selection spanning the folded row and its result lists the result once.
#[tokio::test]
async fn range_detail_lists_the_folded_run_once() {
    let (mut h, folded) = browsing_run().await;
    h.tui().app.transcript_selection_anchor = Some(folded);
    h.tui().app.transcript_focus = Some(folded + 2);
    let text = detail_text(&mut h);
    assert_eq!(text.matches("result of w3").count(), 1, "{text}");
    assert_eq!(text.matches("call 3 of 3").count(), 1, "{text}");
    assert!(text.contains("done"), "{text}");
}

/// At a narrow width the marker still fits on the folded row.
#[tokio::test]
async fn fold_marker_survives_a_narrow_terminal() {
    let mut h = TuiTestHarness::with_size(30, 12).await;
    h.tui().clear_transcript();
    send(&mut h, three_waits()).await;
    let screen = screen(&mut h);
    assert!(screen.lines().any(|line| line.contains("×3")), "{screen}");
    insta::assert_snapshot!("tool_fold_narrow", screen);
}

fn call_index(h: &mut TuiTestHarness, call: &str) -> usize {
    h.tui()
        .app
        .transcript
        .iter()
        .position(
            |item| matches!(item, TranscriptItem::ToolCall { id: Some(id), .. } if id == call),
        )
        .unwrap()
}

/// Under a pending interaction the reading view never draws the main
/// transcript, so the root detail view and its key handler must refold on
/// their own: a run that grows while the view is open moves the focus to the
/// new folded row instead of leaving it, and copy, on a hidden member.
#[tokio::test]
async fn root_detail_view_refolds_while_an_interaction_is_pending() {
    use crate::interaction_confirmation::{InteractionEvent, InteractionKey, PendingConfirmation};
    use crate::types::{InteractionFocus, ModalState};

    let mut h = harness().await;
    send(&mut h, three_waits()).await;
    let w3 = call_index(&mut h, "w3");
    h.tui().app.transcript_browsing = true;
    h.tui().app.transcript_focus = Some(w3);
    h.tui().open_detail_view_for_focused_item();
    let (_, generation) = h.tui().current_interaction_generation_for_test();
    h.tui()
        .handle_tui_event(TuiEvent::Interaction(InteractionEvent::Snapshot {
            generation,
            pending: Ok(Some(PendingConfirmation {
                key: InteractionKey {
                    id: "i1".into(),
                    request_seq: 3,
                },
                kind: "confirm".into(),
                message: "allow?".into(),
                payload: serde_json::json!({ "message": "allow?" }),
                pending_count: 1,
            })),
        }))
        .await
        .unwrap();
    assert!(matches!(
        h.tui().app.modal,
        Some(ModalState::ConfirmInteraction(_))
    ));
    assert_eq!(h.tui().app.interaction_focus, InteractionFocus::Reading);

    // A key in the detail view refolds before acting.
    send(&mut h, vec![started("w4", Some("k")), completed("w4")]).await;
    let w4 = call_index(&mut h, "w4");
    press(&mut h, KeyCode::Down).await;
    assert_eq!(h.tui().app.transcript_focus, Some(w4));
    assert!(detail_text(&mut h).contains("call 4 of 4"));

    // So does drawing it, with no key in between.
    send(&mut h, vec![started("w5", Some("k")), completed("w5")]).await;
    let w5 = call_index(&mut h, "w5");
    let screen = screen(&mut h);
    assert_eq!(h.tui().app.transcript_focus, Some(w5));
    assert!(screen.contains("pending"), "{screen}");
    assert!(detail_text(&mut h).contains("call 5 of 5"));
}

// Sub-agent rows driven by real progress and completion events. The child's
// status row and its reply belong to the latest wait, so they render after
// the folded row, as the history rebuild places them.
mod sub_agent_rows {
    use super::*;
    use harnx_core::event::{SubAgentProgress, SubAgentProgressStatus, TurnEvent};

    const CHILD: &str = "childsess";

    fn progress(call: &str, status: SubAgentProgressStatus) -> SubAgentProgress {
        SubAgentProgress {
            pending_interaction: None,
            invocation_id: "inv-1".into(),
            agent: "metis".into(),
            session_id: CHILD.into(),
            status,
            elapsed_ms: 1_000,
            usage: harnx_core::api_types::CompletionTokenUsage::new(Some(10), Some(5), None),
            tool_call_count: 2,
            title: None,
            tool_call_id: Some(call.into()),
        }
    }

    fn progress_event(call: &str) -> AgentEvent {
        AgentEvent::Turn(TurnEvent::SubAgentProgress(progress(
            call,
            SubAgentProgressStatus::Running,
        )))
    }

    /// A wait or prompt result: still running, or settled with a reply.
    fn output(call: &str, settled: bool) -> serde_json::Value {
        let status = if settled {
            SubAgentProgressStatus::Done
        } else {
            SubAgentProgressStatus::Running
        };
        let mut output = serde_json::json!({
            "session_id": CHILD,
            "prompt_id": "prompt-1",
            "status": if settled { "completed" } else { "pending" },
            "terminal": settled,
            "sub_agent": { "agent": "metis", "session_id": CHILD },
            "sub_agent_progress": serde_json::to_value(progress(call, status)).unwrap(),
        });
        if settled {
            output["response"] = format!("reply from {call}").into();
        }
        output
    }

    fn call_started(id: &str, name: &str, key: Option<&str>) -> AgentEvent {
        AgentEvent::Tool(ToolEvent::Started {
            id: id.into(),
            name: name.into(),
            kind: ToolKind::Other,
            markdown: Some(format!("@ pantheon/metis [childsess] wait {id}")),
            input: serde_json::json!({}),
            locations: vec![],
            coalesce_key: key.map(str::to_string),
        })
    }

    fn call_completed(id: &str, settled: bool) -> AgentEvent {
        AgentEvent::Tool(ToolEvent::Completed {
            id: id.into(),
            output: output(id, settled),
            markdown: None,
        })
    }

    /// Start a wait, report the child's progress under it, then complete it.
    fn wait(id: &str, settled: bool) -> Vec<AgentEvent> {
        vec![
            call_started(id, WAIT, Some("k")),
            progress_event(id),
            call_completed(id, settled),
        ]
    }

    fn line_of(screen: &str, needle: &str) -> usize {
        screen
            .lines()
            .position(|line| line.contains(needle))
            .unwrap_or_else(|| panic!("{needle:?} not on screen:\n{screen}"))
    }

    /// Visible rows once folded, as `kind owner`, so live and history can be
    /// compared without the call labels each path renders differently.
    fn visible_rows(transcript: &[TranscriptItem]) -> Vec<String> {
        let fold = crate::tool_fold::TranscriptFold::compute(transcript);
        transcript
            .iter()
            .enumerate()
            .filter(|(index, _)| !fold.is_hidden(*index))
            .filter_map(|(index, item)| match item {
                TranscriptItem::ToolCall { id, .. } => Some(format!(
                    "call {} x{}",
                    id.as_deref().unwrap_or("-"),
                    fold.count_at(index).unwrap_or(1)
                )),
                TranscriptItem::ToolResultMarkdown { tool_call_id, .. } => {
                    Some(format!("result {}", tool_call_id.as_deref().unwrap_or("-")))
                }
                TranscriptItem::SubAgentSession { tool_call_id, .. } => {
                    Some(format!("child {}", tool_call_id.as_deref().unwrap_or("-")))
                }
                _ => None,
            })
            .collect()
    }

    fn history_rows(h: &mut TuiTestHarness, results: Vec<(&str, bool)>) -> Vec<String> {
        let calls = results
            .into_iter()
            .map(|(id, settled)| (id, WAIT, Some("k"), settled))
            .collect();
        history_rows_for(h, calls)
    }

    /// Rebuild `(id, tool, coalesce key, settled)` results from history, one
    /// tool round each, and return the visible rows.
    fn history_rows_for(
        h: &mut TuiTestHarness,
        calls: Vec<(&str, &str, Option<&str>, bool)>,
    ) -> Vec<String> {
        let messages = calls
            .into_iter()
            .map(|(id, name, key, settled)| {
                let call = harnx_core::tool::ToolCall::new(
                    name.into(),
                    serde_json::json!({}),
                    Some(id.into()),
                    None,
                );
                let mut result = harnx_core::tool::ToolResult::new(call, output(id, settled));
                result.coalesce_key = key.map(str::to_string);
                Message::new(
                    MessageRole::Tool,
                    MessageContent::ToolCalls(MessageContentToolCalls::new(
                        vec![result],
                        String::new(),
                        None,
                    )),
                )
            })
            .collect::<Vec<_>>();
        let cluster = h.tui().current_session_cluster();
        let items = crate::lifecycle::messages_to_transcript_items_for_cluster(
            &messages,
            &HashMap::new(),
            Some(&cluster),
        );
        visible_rows(&items)
    }

    #[tokio::test]
    async fn running_child_row_follows_the_latest_wait() {
        let mut h = harness().await;
        let mut events = wait("w1", false);
        events.extend(wait("w2", false));
        events.extend([call_started("w3", WAIT, Some("k")), progress_event("w3")]);
        send(&mut h, events).await;
        let screen = screen(&mut h);
        let folded = line_of(&screen, "wait w3 ×3");
        assert!(folded < line_of(&screen, "@ metis ["), "{screen}");
        assert!(!screen.contains("wait w1"), "{screen}");
    }

    #[tokio::test]
    async fn settled_reply_and_child_row_follow_the_folded_row_like_history() {
        let mut h = harness().await;
        let mut events = wait("w1", false);
        events.extend(wait("w2", false));
        events.extend(wait("w3", true));
        send(&mut h, events).await;
        let live = screen(&mut h);
        let folded = line_of(&live, "×3");
        let reply = line_of(&live, "reply from w3");
        assert!(
            folded < reply && reply < line_of(&live, "@ metis ["),
            "{live}"
        );

        let live_rows = visible_rows(&h.tui().app.transcript);
        assert_eq!(live_rows, ["call w3 x3", "result w3", "child w3"]);
        let history = history_rows(&mut h, vec![("w1", false), ("w2", false), ("w3", true)]);
        assert_eq!(live_rows, history);
        insta::assert_snapshot!("tool_fold_child_settled", live);
    }

    #[tokio::test]
    async fn child_row_leaves_a_timed_out_prompt_for_the_waits_after_it() {
        const PROMPT: &str = "pantheon_session_prompt";
        let mut h = harness().await;
        send(
            &mut h,
            vec![
                call_started("p", PROMPT, None),
                progress_event("p"),
                call_completed("p", false),
                assistant("still running, waiting"),
            ],
        )
        .await;
        let mut events = wait("w1", false);
        events.extend(wait("w2", true));
        send(&mut h, events).await;
        let screen = screen(&mut h);
        let text = line_of(&screen, "still running, waiting");
        let folded = line_of(&screen, "wait w2 ×2");
        let reply = line_of(&screen, "reply from w2");
        let row = line_of(&screen, "@ metis [");
        assert!(text < folded && folded < reply && reply < row, "{screen}");
        insta::assert_snapshot!("tool_fold_child_after_prompt", screen);
    }

    /// The child already finished when the second wait asks again: the
    /// second wait takes the status row over and gets its own reply.
    #[tokio::test]
    async fn repeated_wait_on_a_settled_child_follows_the_latest_wait() {
        let mut h = harness().await;
        let mut events = wait("w1", true);
        events.extend(wait("w2", true));
        send(&mut h, events).await;
        let rows = visible_rows(&h.tui().app.transcript);
        assert_eq!(rows, ["call w2 x2", "result w2", "child w2"]);
        assert_eq!(rows, history_rows(&mut h, vec![("w1", true), ("w2", true)]));
        let screen = screen(&mut h);
        let folded = line_of(&screen, "wait w2 ×2");
        let reply = line_of(&screen, "reply from w2");
        assert!(
            folded < reply && reply < line_of(&screen, "@ metis ["),
            "{screen}"
        );
        assert!(!screen.contains("reply from w1"), "{screen}");
    }

    /// Two waits issued together settle out of order: the earlier wait's late
    /// reply stays with that wait instead of replacing the later one's.
    #[tokio::test]
    async fn parallel_waits_settling_out_of_order_keep_their_own_replies() {
        let mut h = harness().await;
        send(
            &mut h,
            vec![
                call_started("w1", WAIT, Some("k")),
                call_started("w2", WAIT, Some("k")),
                progress_event("w1"),
                progress_event("w2"),
                call_completed("w2", true),
                call_completed("w1", true),
            ],
        )
        .await;
        let rows = visible_rows(&h.tui().app.transcript);
        assert_eq!(rows, ["call w2 x2", "result w2", "child w2"]);
        assert_eq!(rows, history_rows(&mut h, vec![("w1", true), ("w2", true)]));
        let screen = screen(&mut h);
        assert!(screen.contains("reply from w2"), "{screen}");
        assert!(!screen.contains("reply from w1"), "{screen}");
        // The hidden member keeps its reply for the detail view.
        let w1_reply = h.tui().app.transcript.iter().any(|item| {
            matches!(item, TranscriptItem::ToolResultMarkdown { text, tool_call_id: Some(id), .. }
                if id == "w1" && text.contains("reply from w1"))
        });
        assert!(w1_reply);
    }

    /// Progress from an earlier wait that arrives after a later wait took
    /// the row over leaves the row with the later wait.
    #[tokio::test]
    async fn late_progress_from_an_earlier_wait_does_not_pull_the_row_back() {
        let mut h = harness().await;
        send(
            &mut h,
            vec![
                call_started("w1", WAIT, Some("k")),
                call_started("w2", WAIT, Some("k")),
                progress_event("w2"),
                progress_event("w1"),
            ],
        )
        .await;
        assert_eq!(
            visible_rows(&h.tui().app.transcript),
            ["call w2 x2", "child w2"]
        );
    }

    /// Launcher plus waits: live and reload agree on the folded wait run, but
    /// not on the launcher. Live, the child keeps one status row and moves it
    /// to the latest call that reports on it, so the launcher's row goes with
    /// it. A reload rebuilds a status row for every result that names the
    /// child, so the launcher keeps one. This pins that difference until the
    /// two paths agree.
    #[tokio::test]
    async fn launcher_then_waits_fold_alike_but_place_the_launcher_row_differently() {
        const SEND: &str = "pantheon_session_send";
        const PROMPT: &str = "pantheon_session_prompt";
        // (launcher tool, launcher settled, waits as (id, settled))
        type Case = (&'static str, bool, &'static [(&'static str, bool)]);
        let cases: [Case; 3] = [
            // session_send dispatched, still running; waits until it settles.
            (SEND, false, &[("w1", false), ("w2", true)]),
            // session_send whose inline wait already settled; one more wait.
            (SEND, true, &[("w1", true)]),
            // Synchronous session_prompt that returned before the child
            // finished; a wait picks it up.
            (PROMPT, false, &[("w1", true)]),
        ];
        for (launcher, launcher_settled, waits) in cases {
            let mut h = harness().await;
            let mut events = vec![
                call_started("l", launcher, None),
                progress_event("l"),
                call_completed("l", launcher_settled),
            ];
            for (id, settled) in waits {
                events.extend(wait(id, *settled));
            }
            send(&mut h, events).await;
            let live = visible_rows(&h.tui().app.transcript);

            let mut calls = vec![("l", launcher, None, launcher_settled)];
            calls.extend(
                waits
                    .iter()
                    .map(|(id, settled)| (*id, WAIT, Some("k"), *settled)),
            );
            let history = history_rows_for(&mut h, calls);

            let last = waits.last().unwrap().0;
            let mut launcher_rows = vec!["call l x1".to_string()];
            if launcher_settled {
                launcher_rows.push("result l".into());
            }
            let run = vec![
                format!("call {last} x{}", waits.len()),
                format!("result {last}"),
                format!("child {last}"),
            ];
            let case = format!("{launcher} settled={launcher_settled}");
            // The folded run itself matches.
            assert!(live.ends_with(&run), "{case} live: {live:?}");
            assert!(history.ends_with(&run), "{case} history: {history:?}");
            // Live: the launcher's status row moved down to the latest wait.
            assert_eq!(
                live,
                [launcher_rows.clone(), run.clone()].concat(),
                "{case}"
            );
            // Reload: the launcher keeps a status row of its own.
            launcher_rows.push("child l".into());
            assert_eq!(history, [launcher_rows, run].concat(), "{case}");
        }
    }
}
