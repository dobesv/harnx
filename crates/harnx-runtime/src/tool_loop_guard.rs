//! Applies the tool-repetition guard to one tool round: decides which calls
//! run, notes results that repeat, replaces a result the model already has
//! from before a compaction with a pointer to it, and reports a stop.

use crate::config::{GlobalConfig, Input};
use crate::tool::{ToolCall, ToolEvalContext, ToolResult};
use harnx_core::event::{AgentEvent, NoticeEvent};
use harnx_core::loop_guard::{
    append_note, EarlierResult, GuardModes, RepetitionTerminal, ResultVerdict, ToolRepeatGuard,
    ToolRepeatVerdict,
};
use harnx_core::message::{Message, MessageContent};
use parking_lot::Mutex;
use serde_json::json;
use std::sync::Arc;

/// The guard for one turn's tool loop.
pub type ToolLoopGuardHandle = Arc<Mutex<ToolRepeatGuard>>;

pub(crate) enum Screened {
    Proceed {
        to_eval: Vec<ToolCall>,
        refused: Vec<ToolResult>,
    },
    Stop(RepetitionTerminal),
}

/// Start a tool round on the turn's guard. Returns the guard to screen the
/// round with, or `None` when loop detection is off for the active agent.
pub(crate) fn begin_round<'a>(
    guard: Option<&'a Mutex<ToolRepeatGuard>>,
    config: &GlobalConfig,
    input: &Input,
    eval: &ToolEvalContext,
) -> Option<&'a Mutex<ToolRepeatGuard>> {
    let detection = config
        .read()
        .loop_detection
        .resolve(input.agent().loop_detection());
    let modes = GuardModes {
        tool_calls: detection.tool_calls,
        repeated_results: detection.repeated_results,
        // A pointer is only an answer for an agent that can follow it.
        pointers: eval
            .allowed_tool_names
            .contains(crate::session_history::TOOL_NAME),
    };
    let guard = guard.filter(|_| modes.tool_calls || modes.repeated_results)?;
    let user_message_arrived = input.injected_user_text().is_some();
    let marker = compaction_marker(config);
    let mut state = guard.lock();
    state.configure(modes);
    state.begin_round(user_message_arrived, marker);
    drop(state);
    Some(guard)
}

/// Decide which of this round's calls run. Refused calls get their error
/// result here and are shown as blocked.
pub(crate) fn screen_round(
    guard: Option<&Mutex<ToolRepeatGuard>>,
    calls: &[ToolCall],
    eval: &ToolEvalContext,
) -> Screened {
    let Some(guard) = guard else {
        return Screened::Proceed {
            to_eval: calls.to_vec(),
            refused: Vec::new(),
        };
    };
    let mut guard = guard.lock();
    // A round's calls are one model response.
    guard.begin_batch();
    let now = chrono::Utc::now();
    let mut to_eval = Vec::new();
    let mut refused = Vec::new();
    // Screen the calls the engine would run. It keeps one call per id, so a
    // copy is not another request and must not count as one.
    for call in ToolCall::dedup(calls.to_vec()) {
        match guard.decide(&call, now) {
            ToolRepeatVerdict::Run => to_eval.push(call),
            ToolRepeatVerdict::Refuse(refusal) => {
                let output = json!({
                    "is_error": true,
                    "error": refusal.message(),
                    "loop_guard": "refused",
                });
                (eval.emit_tool_blocked_fn)(&call, &output);
                refused.push(ToolResult::new(call, output));
            }
            ToolRepeatVerdict::Stop(terminal) => return Screened::Stop(terminal),
        }
    }
    Screened::Proceed { to_eval, refused }
}

/// A finished round: its results, and the stop when the round was one too
/// many that returned only results the model already has.
pub(crate) struct FinishedRound {
    pub(crate) results: Vec<ToolResult>,
    pub(crate) stop: Option<RepetitionTerminal>,
}

/// Record executed results, note the ones that repeat, and merge in the
/// refusals in the order the model requested the calls.
pub(crate) fn finish_round(
    guard: Option<&Mutex<ToolRepeatGuard>>,
    config: &GlobalConfig,
    mut results: Vec<ToolResult>,
    refused: Vec<ToolResult>,
    calls: &[ToolCall],
) -> FinishedRound {
    let stop = guard.and_then(|guard| {
        let mut guard = guard.lock();
        note_repeats(&mut guard, config, &mut results);
        guard.end_round()
    });
    if !refused.is_empty() {
        results.extend(refused);
        results = order_by_calls(results, calls);
    }
    FinishedRound { results, stop }
}

/// The result every call in a stopped round gets.
pub(crate) fn stopped_output(terminal: &RepetitionTerminal) -> serde_json::Value {
    json!({
        "is_error": true,
        "error": format!("harnx ended the turn: {}.", terminal.reason()),
        "loop_guard": "stopped",
    })
}

fn note_repeats(guard: &mut ToolRepeatGuard, config: &GlobalConfig, results: &mut [ToolResult]) {
    let now = chrono::Utc::now();
    for result in results {
        // Both judge the result as the tool returned it.
        let note = guard.record(&result.call, &result.output, now);
        let verdict = guard.record_result(&result.call, &result.output);
        let text = match verdict {
            ResultVerdict::Pointer(earlier) => {
                let pointer = earlier.pointer_output(&result.output, entry_of(config, &earlier));
                let text = harnx_core::loop_guard::pointer_note(&pointer)
                    .unwrap_or_default()
                    .to_string();
                result.output = pointer;
                // The body's images and other parts go with it.
                result.content.clear();
                text
            }
            ResultVerdict::Withheld(earlier) => {
                // The marker records the raw output's digest too, so a replay
                // can give the call guard what it saw here.
                let marker = earlier.withheld_output(&result.output);
                let text = harnx_core::loop_guard::pointer_note(&marker)
                    .unwrap_or_default()
                    .to_string();
                result.output = marker;
                result.content.clear();
                text
            }
            ResultVerdict::Reread(earlier) => {
                let text = earlier.reread_note(entry_of(config, &earlier), guard.pointers());
                append_note(&mut result.output, &text);
                text
            }
            _ => match note {
                Some(note) => {
                    let text = note.text();
                    append_note(&mut result.output, &text);
                    text
                }
                None => continue,
            },
        };
        // The engine already emitted this result to the UI, so show the note
        // live as a notice; the persisted result carries it too.
        harnx_core::sink::emit_agent_event(AgentEvent::Notice(NoticeEvent::Warning(format!(
            "{}: {text}",
            result.call.name
        ))));
    }
}

// The log entry holding the earlier call, so the model can read from there.
fn entry_of(config: &GlobalConfig, earlier: &EarlierResult) -> Option<usize> {
    let id = earlier.call_id.as_deref()?;
    let guard = config.read();
    let session = guard.session.as_ref()?;
    session
        .compressed_messages
        .iter()
        .chain(&session.messages)
        .find(|message| holds_call(message, id))
        .and_then(|message| message.log_seq)
}

fn holds_call(message: &Message, id: &str) -> bool {
    match &message.content {
        MessageContent::ToolCalls(round) => round
            .tool_results
            .iter()
            .any(|result| result.call.id.as_deref() == Some(id)),
        _ => false,
    }
}

// Mid-turn compaction moves history into `compressed_messages`, so its length
// changing means earlier results left the model's context.
fn compaction_marker(config: &GlobalConfig) -> usize {
    config
        .read()
        .session
        .as_ref()
        .map_or(0, |session| session.compressed_messages.len())
}

fn order_by_calls(mut results: Vec<ToolResult>, calls: &[ToolCall]) -> Vec<ToolResult> {
    results.sort_by_key(|result| {
        calls
            .iter()
            .position(|call| call.id == result.call.id)
            .unwrap_or(usize::MAX)
    });
    results
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(id: &str) -> ToolCall {
        ToolCall::new(
            "fs_read".into(),
            json!({"path": id}),
            Some(id.to_string()),
            None,
        )
    }

    #[test]
    fn refused_results_are_merged_in_request_order() {
        let calls = vec![call("a"), call("b"), call("c")];
        let executed = vec![
            ToolResult::new(call("c"), json!("c")),
            ToolResult::new(call("a"), json!("a")),
        ];
        let refused = vec![ToolResult::new(call("b"), json!({"loop_guard": "refused"}))];
        let merged = finish_round(None, &GlobalConfig::default(), executed, refused, &calls);
        let ids: Vec<_> = merged
            .results
            .iter()
            .map(|r| r.call.id.clone().unwrap())
            .collect();
        assert_eq!(ids, ["a", "b", "c"]);
    }

    #[test]
    fn without_refusals_the_engine_order_is_kept() {
        let calls = vec![call("a"), call("b")];
        let executed = vec![
            ToolResult::new(call("b"), json!("b")),
            ToolResult::new(call("a"), json!("a")),
        ];
        let kept = finish_round(None, &GlobalConfig::default(), executed, vec![], &calls);
        let ids: Vec<_> = kept
            .results
            .iter()
            .map(|r| r.call.id.clone().unwrap())
            .collect();
        assert_eq!(ids, ["b", "a"]);
    }

    /// A large result, as a tool would return it.
    fn body() -> serde_json::Value {
        json!("x".repeat(harnx_core::loop_guard::RESULT_REPEAT_MIN_BYTES))
    }

    /// Run one response holding `call` through `finish_round`.
    fn finish_one(
        guard: &Mutex<ToolRepeatGuard>,
        config: &GlobalConfig,
        id: &str,
    ) -> FinishedRound {
        let executed = vec![ToolResult::new(call(id), body())];
        finish_round(Some(guard), config, executed, vec![], &[call(id)])
    }

    #[test]
    fn a_result_from_before_a_compaction_is_noted_then_pointed_to_then_stops_the_turn() {
        let config = GlobalConfig::default();
        let guard = Mutex::new(ToolRepeatGuard::default());
        guard.lock().configure(GuardModes {
            pointers: true,
            ..GuardModes::default()
        });
        guard.lock().begin_round(false, 0);
        assert_eq!(finish_one(&guard, &config, "a").results[0].output, body());

        guard.lock().begin_round(false, 3);
        let reread = finish_one(&guard, &config, "b");
        let note = reread.results[0].output.as_str().unwrap();
        assert!(note.starts_with(body().as_str().unwrap()));
        assert!(
            note.contains("[harnx] Same result as before compaction"),
            "{note}"
        );
        assert!(reread.stop.is_none());

        guard.lock().begin_round(false, 6);
        // The first pointer, then two more requests for the same result.
        for id in ["c", "d", "e"] {
            let pointed = finish_one(&guard, &config, id);
            assert_eq!(pointed.results[0].output["loop_guard"], json!("unchanged"));
            assert_eq!(pointed.results[0].output["earlier_call_id"], json!("b"));
            assert!(pointed.stop.is_none());
        }
        let stop = finish_one(&guard, &config, "f")
            .stop
            .expect("asking a third time for a pointed result stops");
        assert_eq!(
            stop.source,
            harnx_core::loop_guard::RepetitionSource::RepeatedResults
        );
    }

    fn history_call(id: &str) -> ToolCall {
        ToolCall::new(
            harnx_core::loop_guard::HISTORY_TOOL.into(),
            harnx_core::loop_guard::read_arguments(Some(3), Some("a")),
            Some(id.to_string()),
            None,
        )
    }

    /// A history page whose rows stay the same while `scanned_through`
    /// drifts, as the provider returns it.
    fn history_page(scanned_through: u64) -> serde_json::Value {
        let payload = json!({
            "events": [{"index": 3, "type": "tool_results", "text": body()}],
            "truncated": false,
            "next_index": null,
            "scanned_through": scanned_through,
            "effective_index_max": scanned_through,
        });
        json!({
            "content": [{"type": "text", "text": payload.to_string()}],
            "structuredContent": payload,
        })
    }

    fn finish_history(
        guard: &Mutex<ToolRepeatGuard>,
        config: &GlobalConfig,
        id: &str,
        scanned_through: u64,
    ) -> FinishedRound {
        let mut executed = ToolResult::new(history_call(id), history_page(scanned_through));
        executed.content = vec![harnx_core::message::MessageContentPart::Text {
            text: "body part".into(),
        }];
        finish_round(
            Some(guard),
            config,
            vec![executed],
            vec![],
            &[history_call(id)],
        )
    }

    #[test]
    fn a_history_read_from_before_a_compaction_is_noted_then_withheld_then_stops_the_turn() {
        let config = GlobalConfig::default();
        let guard = Mutex::new(ToolRepeatGuard::default());
        guard.lock().configure(GuardModes {
            pointers: true,
            ..GuardModes::default()
        });
        guard.lock().begin_round(false, 0);
        let full = finish_history(&guard, &config, "h1", 10);
        assert_eq!(full.results[0].output, history_page(10));

        guard.lock().begin_round(false, 3);
        let reread = finish_history(&guard, &config, "h2", 20);
        let output = &reread.results[0].output;
        assert_eq!(
            output["structuredContent"],
            history_page(20)["structuredContent"]
        );
        let note = output["content"][1]["text"].as_str().unwrap();
        assert!(
            note.starts_with("[harnx] Same history read as before compaction"),
            "{note}"
        );
        assert!(reread.stop.is_none());

        guard.lock().begin_round(false, 6);
        // The first withholding, then two more requests for the same rows.
        for (id, scanned) in [("h3", 30), ("h4", 31), ("h5", 32)] {
            let withheld = finish_history(&guard, &config, id, scanned);
            let marker = &withheld.results[0].output;
            assert_eq!(marker["loop_guard"], json!("withheld"));
            assert!(marker.get("earlier_call_id").is_none());
            assert!(marker.get("earlier_entry").is_none());
            assert!(marker.get("structuredContent").is_none());
            assert!(withheld.results[0].content.is_empty());
            assert!(withheld.stop.is_none(), "{id}");
        }
        let last = finish_history(&guard, &config, "h6", 33);
        assert_eq!(last.results[0].output["loop_guard"], json!("withheld"));
        let stop = last
            .stop
            .expect("asking a third time for withheld rows stops");
        assert_eq!(
            stop.source,
            harnx_core::loop_guard::RepetitionSource::RepeatedResults
        );
    }

    #[test]
    fn with_repeated_results_off_the_result_is_left_alone() {
        let config = GlobalConfig::default();
        let guard = Mutex::new(ToolRepeatGuard::default());
        guard.lock().configure(GuardModes {
            tool_calls: false,
            repeated_results: false,
            pointers: true,
        });
        for marker in [0, 3, 6, 9, 12] {
            guard.lock().begin_round(false, marker);
            let finished = finish_one(&guard, &config, "a");
            assert_eq!(finished.results[0].output, body());
            assert!(finished.stop.is_none());
        }
    }

    async fn eval_context(config: &GlobalConfig) -> ToolEvalContext {
        let scope = harnx_core::instance::ServerScope::new();
        crate::tool::build_tool_eval_context(crate::tool::BuildToolEvalContextParams::new(
            config, &scope,
        ))
        .await
    }

    #[tokio::test]
    async fn drifting_history_reads_are_not_identical_results_to_the_call_guard() {
        let eval = eval_context(&GlobalConfig::default()).await;
        let config = GlobalConfig::default();
        let guard = Mutex::new(ToolRepeatGuard::default());
        guard.lock().begin_round(false, 0);
        // Four executions of the same unpinned read: the rows are the same,
        // the raw outputs are not.
        for (i, id) in ["h1", "h2", "h3", "h4"].into_iter().enumerate() {
            assert!(matches!(
                screen_round(Some(&guard), &[history_call(id)], &eval),
                Screened::Proceed { refused, .. } if refused.is_empty()
            ));
            finish_history(&guard, &config, id, 10 + i as u64);
        }
        let Screened::Proceed { to_eval, refused } =
            screen_round(Some(&guard), &[history_call("h5")], &eval)
        else {
            panic!("a fifth read runs");
        };
        assert!(refused.is_empty());
        assert_eq!(to_eval.len(), 1);
    }

    #[tokio::test]
    async fn over_limit_calls_in_one_round_are_refused_and_the_next_round_stops() {
        let eval = eval_context(&GlobalConfig::default()).await;
        let guard = Mutex::new(ToolRepeatGuard::default());
        let now = chrono::Utc::now();
        for _ in 0..4 {
            guard.lock().record(&call("a"), &json!("same"), now);
            guard.lock().record(&call("b"), &json!("same"), now);
        }

        // The model sent both calls before it had seen either refusal.
        let Screened::Proceed { to_eval, refused } =
            screen_round(Some(&guard), &[call("a"), call("b")], &eval)
        else {
            panic!("two refusals in one response must not end the turn");
        };
        assert!(to_eval.is_empty());
        assert_eq!(refused.len(), 2);

        // Asking again in the next round, after seeing them, ends the turn.
        assert!(matches!(
            screen_round(Some(&guard), &[call("b")], &eval),
            Screened::Stop(_)
        ));
    }

    #[tokio::test]
    async fn a_call_sent_twice_under_one_id_is_refused_once() {
        let eval = eval_context(&GlobalConfig::default()).await;
        let guard = Mutex::new(ToolRepeatGuard::default());
        let now = chrono::Utc::now();
        for _ in 0..4 {
            guard.lock().record(&call("a"), &json!("same"), now);
        }

        // The engine runs one call per id, so the copy is not a second request
        // and must not turn the refusal into a stop.
        let Screened::Proceed { to_eval, refused } =
            screen_round(Some(&guard), &[call("a"), call("a")], &eval)
        else {
            panic!("a duplicated call must be refused, not stopped");
        };
        assert!(to_eval.is_empty());
        assert_eq!(refused.len(), 1);
    }
}
