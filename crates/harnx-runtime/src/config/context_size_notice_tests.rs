//! Context-size notes, driven through `prepare_notice` over a durable
//! session (replayed from a capture log, appending back to it) the way
//! `prepare_round_input` runs it before each model request.

use super::*;
use crate::config::session_persistence::SessionAppendSink;
use crate::config::{Agent, Config, ConfigLock};
use harnx_core::session::{ContextTokens, Session, ToolOutput};
use harnx_core::tool::ToolCall;
use serde_json::json;
use std::sync::Mutex;

const PROMPT: &str = "Rename the parser module and keep the public API.";
const COMPACT_TOOL: &str = crate::session_compact_tool::TOOL_NAME;

#[derive(Default)]
struct Log(Mutex<Vec<(usize, SessionLogEntry)>>);

impl SessionAppendSink for Log {
    fn append(&self, entry: &SessionLogEntry) -> Result<u64> {
        let mut entries = self.0.lock().unwrap();
        let seq = entries.len() + 1;
        entries.push((seq, entry.clone()));
        Ok(seq as u64)
    }
}

impl Log {
    fn entries(&self) -> Vec<(usize, SessionLogEntry)> {
        self.0.lock().unwrap().clone()
    }

    /// Ids of the context-size notes in the log, in append order.
    fn note_ids(&self) -> Vec<String> {
        self.entries()
            .into_iter()
            .filter_map(|(_, entry)| match entry {
                SessionLogEntry::Message { id: Some(id), .. }
                    if parse_context_size_note_id(&id).is_some() =>
                {
                    Some(id)
                }
                _ => None,
            })
            .collect()
    }
}

struct Setup {
    /// Front-matter `compact_notice_tokens`; `None` leaves it out.
    notice: Option<usize>,
    threshold: usize,
    tools: Vec<&'static str>,
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            notice: Some(180_000),
            threshold: 600_000,
            tools: vec![COMPACT_TOOL, crate::session_history::TOOL_NAME],
        }
    }
}

fn agent(setup: &Setup) -> Agent {
    let mut front = String::from("---\n");
    if let Some(notice) = setup.notice {
        front.push_str(&format!("compact_notice_tokens: {notice}\n"));
    }
    front.push_str(&format!("compress_threshold: {}\n", setup.threshold));
    front.push_str("use_tools:\n");
    for tool in &setup.tools {
        front.push_str(&format!("  - {tool}\n"));
    }
    front.push_str("---\nYou are a test agent.\n");
    Agent::new(harnx_core::agent_config::AgentConfig::from_markdown("sizer", &front).unwrap())
}

fn user(id: &str, text: &str) -> SessionLogEntry {
    SessionLogEntry::Message {
        id: Some(id.into()),
        role: MessageRole::User,
        content: MessageContent::Text(text.into()),
        timestamp: None,
        fence_token: None,
    }
}

/// An `fs_read` round whose result is `repeat` copies of a phrase.
fn read_round(id: &str, repeat: usize) -> [SessionLogEntry; 2] {
    [
        SessionLogEntry::ToolCalls {
            text: String::new(),
            thought: None,
            calls: vec![ToolCall::new(
                "fs_read".into(),
                json!({"path": format!("src/{id}.rs")}),
                Some(id.into()),
                None,
            )],
            timestamp: None,
            fence_token: None,
        },
        SessionLogEntry::ToolResults {
            handoff_selection: None,
            results: vec![ToolOutput {
                user_surfaces: Vec::new(),
                id: Some(id.into()),
                name: "fs_read".into(),
                output: json!({"text": "parser source ".repeat(repeat)}),
                markdown: None,
                content: vec![],
                switch_agent: None,
                coalesce_key: None,
            }],
            timestamp: None,
        },
    ]
}

/// Earlier work with four reads of different sizes, then the current prompt,
/// which the loop has already persisted when the round's notices run. By
/// size: `read-big`, `read-mid`, `read-small`, then `read-tiny`, which the
/// note leaves out.
fn history() -> Vec<SessionLogEntry> {
    let mut entries = vec![user("prompt-0", "Look at the parser.")];
    entries.extend(read_round("read-small", 400));
    entries.extend(read_round("read-tiny", 20));
    entries.extend(read_round("read-big", 2_000));
    entries.extend(read_round("read-mid", 1_000));
    entries.push(user("prompt-1", PROMPT));
    entries
}

fn replay(entries: &[(usize, SessionLogEntry)], config: &Config) -> Session {
    let base = crate::config::session::new(config, "context-size", None).unwrap();
    crate::config::session::replay_nats_entries_into_session(entries, "context-size", base, false)
        .unwrap()
}

fn harness(setup: Setup, entries: Vec<SessionLogEntry>) -> (GlobalConfig, Arc<Log>) {
    let log = Arc::new(Log::default());
    for entry in &entries {
        log.append(entry).unwrap();
    }
    let mut config = Config {
        agent: Some(agent(&setup)),
        ..Default::default()
    };
    let mut session = replay(&log.entries(), &config);
    session.runtime = Some(Arc::new(log.clone() as Arc<dyn SessionAppendSink>));
    config.session = Some(session);
    (Arc::new(ConfigLock::new(config)), log)
}

/// Rebuild the session from the log, as a restarted worker would.
fn reload(config: &GlobalConfig, log: &Arc<Log>) {
    let mut session = replay(&log.entries(), &config.read());
    session.runtime = Some(Arc::new(log.clone() as Arc<dyn SessionAppendSink>));
    config.write().session = Some(session);
}

/// Make the provider-anchored size of the next request exactly `tokens`:
/// the anchor's estimate covers anything the estimate could add since.
fn anchor(config: &GlobalConfig, tokens: usize) {
    let mut guard = config.write();
    let model = guard.agent.as_ref().unwrap().model().id().to_string();
    guard.session.as_mut().unwrap().context_tokens = Some(ContextTokens {
        model: model.clone(),
        session_model: model,
        tokens,
        message_estimate: usize::MAX / 2,
        request_estimate: usize::MAX / 2,
    });
}

/// The round input of a new user prompt.
fn fresh_input(config: &GlobalConfig) -> Input {
    let mut input = crate::config::input::from_str(config, PROMPT, None);
    input.skip_user_log_append = true;
    input
}

/// Run the notice for a fresh prompt at `tokens`; the note it attached.
fn note_at(config: &GlobalConfig, tokens: usize) -> Option<Message> {
    anchor(config, tokens);
    let mut input = fresh_input(config);
    prepare_notice(config, &mut input).unwrap();
    input.context_size_note
}

fn text(message: &Message) -> String {
    message.content.to_text()
}

const GENTLE: &str =
    "Consider compacting at the next natural boundary, such as when the current step is done.";
const FIRM: &str = "The context is at least twice the notice threshold. Compact at the next \
natural boundary, such as when the current step is done.";

fn compact_line() -> String {
    format!(
        "To compact, call `{COMPACT_TOOL}` with notes on where the work stands and what comes next."
    )
}

#[test]
fn no_note_when_notice_threshold_is_unset_or_zero() {
    for notice in [None, Some(0)] {
        let (config, log) = harness(
            Setup {
                notice,
                ..Default::default()
            },
            history(),
        );
        let before = log.entries().len();
        assert!(note_at(&config, 5_000_000).is_none(), "{notice:?}");
        assert_eq!(log.entries().len(), before, "{notice:?} persisted nothing");
    }
}

#[test]
fn fresh_prompt_over_threshold_gets_full_note_last_in_request() {
    let (config, log) = harness(Setup::default(), history());
    anchor(&config, 190_000);
    let mut input = fresh_input(&config);
    prepare_notice(&config, &mut input).unwrap();
    let note = input.context_size_note.clone().expect("note at 1×");
    assert_eq!(
        note.id.as_deref(),
        Some("runtime-note-v1-context-size-0.180000-1")
    );

    let text = text(&note);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines[0],
        "[Runtime note] Context size: about 190,000 tokens in use, past 1× the 180,000-token \
notice threshold."
    );
    assert_eq!(
        lines[1],
        "Thresholds: notice 180,000 tokens; automatic compaction at 600,000 tokens."
    );
    let share: usize = lines[2]
        .strip_prefix("Tool results are about ")
        .and_then(|rest| {
            rest.strip_suffix("% of the context (approximate, estimated from their size).")
        })
        .expect(lines[2])
        .parse()
        .unwrap();
    // Four reads dominate this request's bytes.
    assert!((50..=100).contains(&share), "share {share}");
    assert_eq!(lines[3], "Largest tool results (approximate tokens):");
    // The three largest, largest first; the smallest is left out.
    let mut ranked = Vec::new();
    for (line, call) in lines[4..7]
        .iter()
        .zip(["read-big", "read-mid", "read-small"])
    {
        let tokens = line
            .strip_prefix(&format!("- fs_read (call {call}): ~"))
            .and_then(|rest| rest.strip_suffix(" tokens"))
            .unwrap_or_else(|| panic!("{line} should name {call}"));
        ranked.push(tokens.replace(',', "").parse::<usize>().unwrap());
    }
    assert!(
        ranked.windows(2).all(|pair| pair[0] > pair[1]),
        "{ranked:?}"
    );
    assert!(!text.contains("read-tiny"));
    assert_eq!(lines[7], GENTLE);
    assert_eq!(lines[8], compact_line());
    assert_eq!(lines.len(), 9);

    // Persisted before the request, and sent as the request's last message,
    // right after the prompt.
    let (_, last) = log.entries().pop().unwrap();
    assert!(matches!(
        last,
        SessionLogEntry::Message { id: Some(ref id), ref content, .. }
            if *id == "runtime-note-v1-context-size-0.180000-1" && content.to_text() == text
    ));
    let messages = crate::config::input::build_messages(&input, &config).unwrap();
    let tail: Vec<String> = messages[messages.len() - 2..]
        .iter()
        .map(|message| message.content.to_text())
        .collect();
    assert_eq!(tail, [PROMPT.to_string(), text.clone()]);
    assert_eq!(
        messages.iter().filter(|m| m.id == note.id).count(),
        1,
        "the note is sent once"
    );
}

#[test]
fn note_fires_when_automatic_compaction_is_off() {
    let (config, _) = harness(
        Setup {
            threshold: 0,
            ..Default::default()
        },
        history(),
    );
    let note = note_at(&config, 190_000).expect("notes don't depend on the hard threshold");
    assert_eq!(
        text(&note).lines().nth(1),
        Some("Thresholds: notice 180,000 tokens; automatic compaction is off.")
    );
}

#[test]
fn one_note_per_multiple_with_firmer_wording_from_the_second() {
    let (config, log) = harness(Setup::default(), history());
    assert!(note_at(&config, 179_999).is_none());
    let first = note_at(&config, 185_000).expect("first crossing of 1×");
    assert!(text(&first).contains(GENTLE));
    assert!(!text(&first).contains("at least twice"));
    for tokens in [190_000, 200_000, 359_999] {
        assert!(note_at(&config, tokens).is_none(), "{tokens} is still 1×");
    }
    let second = note_at(&config, 361_000).expect("crossing 2×");
    assert!(text(&second).starts_with(
        "[Runtime note] Context size: about 361,000 tokens in use, past 2× the 180,000-token"
    ));
    assert!(text(&second).contains(FIRM));
    assert!(!text(&second).contains(GENTLE));
    assert_eq!(
        log.note_ids(),
        [
            "runtime-note-v1-context-size-0.180000-1",
            "runtime-note-v1-context-size-0.180000-2"
        ]
    );
}

#[test]
fn a_jump_notes_only_the_highest_multiple_and_a_drop_notes_nothing() {
    let (config, log) = harness(Setup::default(), history());
    note_at(&config, 185_000).expect("1×");
    let jump = note_at(&config, 545_000).expect("3×");
    assert_eq!(
        jump.id.as_deref(),
        Some("runtime-note-v1-context-size-0.180000-3")
    );
    assert!(text(&jump).contains("past 3× the 180,000-token"));
    assert!(note_at(&config, 400_000).is_none(), "2× is below the mark");
    assert_eq!(
        log.note_ids(),
        [
            "runtime-note-v1-context-size-0.180000-1",
            "runtime-note-v1-context-size-0.180000-3"
        ]
    );
}

#[test]
fn a_changed_notice_threshold_is_not_held_back_by_old_notes() {
    let (config, log) = harness(Setup::default(), history());
    // 3× of 180,000.
    note_at(&config, 545_000).expect("3× of the old threshold");
    // Raised so the same request is only 1×; the old 3× mustn't suppress it.
    config.write().agent = Some(agent(&Setup {
        notice: Some(500_000),
        ..Default::default()
    }));
    let note = note_at(&config, 545_000).expect("1× of the new threshold");
    assert_eq!(
        note.id.as_deref(),
        Some("runtime-note-v1-context-size-0.500000-1")
    );
    assert!(note_at(&config, 600_000).is_none(), "1× already noted");
    assert_eq!(
        log.note_ids(),
        [
            "runtime-note-v1-context-size-0.180000-3",
            "runtime-note-v1-context-size-0.500000-1"
        ]
    );
}

#[test]
fn continue_and_regenerate_inputs_get_no_note() {
    let (config, log) = harness(Setup::default(), history());
    anchor(&config, 190_000);
    let before = log.entries().len();

    let mut continued = fresh_input(&config);
    continued.set_continue_output("partial answer");
    prepare_notice(&config, &mut continued).unwrap();
    assert!(continued.context_size_note.is_none());

    let mut regenerated = fresh_input(&config);
    crate::config::input::set_regenerate(&mut regenerated, &config);
    prepare_notice(&config, &mut regenerated).unwrap();
    assert!(regenerated.context_size_note.is_none());

    assert_eq!(log.entries().len(), before, "nothing persisted");
    // The next fresh prompt still gets its note.
    note_at(&config, 190_000).expect("1× on a fresh prompt");
}

/// Compact the session, keeping everything from the last context-size note
/// on, so an old-epoch note survives in the kept tail.
fn compact_keeping_last_note(config: &GlobalConfig) {
    let mut guard = config.write();
    let session = guard.session.as_mut().unwrap();
    let keep_from = session
        .messages
        .iter()
        .rposition(|message| {
            message
                .id
                .as_deref()
                .is_some_and(|id| parse_context_size_note_id(id).is_some())
        })
        .unwrap();
    crate::config::session::compress_keeping_recent(session, "summary".into(), keep_from);
}

#[test]
fn a_compaction_starts_a_new_epoch_even_with_an_old_note_kept() {
    let (config, log) = harness(Setup::default(), history());
    note_at(&config, 370_000).expect("2×");
    compact_keeping_last_note(&config);
    {
        let guard = config.read();
        let session = guard.session.as_ref().unwrap();
        assert_eq!(session.compaction_count, 1);
        assert!(session
            .messages
            .iter()
            .any(|m| m.id.as_deref() == Some("runtime-note-v1-context-size-0.180000-2")));
    }
    let note = note_at(&config, 185_000).expect("the old epoch's 2× doesn't hold back 1×");
    assert_eq!(
        note.id.as_deref(),
        Some("runtime-note-v1-context-size-1.180000-1")
    );
    assert!(note_at(&config, 190_000).is_none());
    assert_eq!(
        log.note_ids(),
        [
            "runtime-note-v1-context-size-0.180000-2",
            // The compaction re-logged the kept note.
            "runtime-note-v1-context-size-0.180000-2",
            "runtime-note-v1-context-size-1.180000-1"
        ]
    );
}

#[test]
fn after_a_compaction_the_note_counts_the_compacted_request() {
    let (config, _) = harness(Setup::default(), history());
    // Before compacting, the anchor says the request is huge.
    anchor(&config, 2_000_000);
    {
        let mut guard = config.write();
        let session = guard.session.as_mut().unwrap();
        let keep_from = session.messages.len() - 1;
        crate::config::session::compress_keeping_recent(session, "summary".into(), keep_from);
        assert!(
            session.context_tokens.is_none(),
            "compaction drops the anchor"
        );
    }
    // Measured as preflight does, tool declarations included.
    let mut probe = fresh_input(&config);
    hard_threshold(&config, &mut probe);
    let compacted = measure_request(&config, &probe).unwrap().tokens;
    assert!(compacted < 100_000, "{compacted}");
    // A notice threshold just under the compacted request: 1×, not the
    // hundreds of multiples the stale anchor would give.
    config.write().agent = Some(agent(&Setup {
        notice: Some(compacted - 1),
        ..Default::default()
    }));
    let mut input = fresh_input(&config);
    prepare_notice(&config, &mut input).unwrap();
    let note = input
        .context_size_note
        .expect("1× of the compacted request");
    assert_eq!(
        note.id,
        Some(format!(
            "runtime-note-v1-context-size-1.{}-1",
            compacted - 1
        ))
    );
    assert!(text(&note).starts_with(&format!(
        "[Runtime note] Context size: about {} tokens in use, past 1× the",
        grouped(compacted)
    )));
}

#[test]
fn dedup_survives_reload_in_both_epochs() {
    let (config, log) = harness(Setup::default(), history());
    note_at(&config, 185_000).expect("1×");
    reload(&config, &log);
    assert!(note_at(&config, 190_000).is_none(), "1× already noted");
    note_at(&config, 370_000).expect("2×");

    compact_keeping_last_note(&config);
    note_at(&config, 185_000).expect("1× in epoch 1");
    reload(&config, &log);
    assert_eq!(
        config.read().session.as_ref().unwrap().compaction_count,
        1,
        "replay counts the Compress entry"
    );
    assert!(note_at(&config, 190_000).is_none(), "epoch 1's 1× survived");
    let next = note_at(&config, 361_000).expect("2× in epoch 1");
    assert_eq!(
        next.id.as_deref(),
        Some("runtime-note-v1-context-size-1.180000-2")
    );
}

#[test]
fn timing_note_comes_first_and_context_size_note_last() {
    let (config, _) = harness(Setup::default(), history());
    anchor(&config, 190_000);
    let now = chrono::Utc::now();
    crate::config::session_timing::start_run(&config, now);
    let mut input = fresh_input(&config);
    crate::config::session_timing::prepare_notice(&config, &mut input, now).unwrap();
    assert!(
        input.timing_context.is_some(),
        "a new run gets a timing note"
    );
    prepare_notice(&config, &mut input).unwrap();
    let note = input.context_size_note.clone().unwrap();
    let messages = crate::config::input::build_messages(&input, &config).unwrap();
    let n = messages.len();
    assert_eq!(messages[n - 3].content.to_text(), PROMPT);
    assert!(harnx_core::timing_identity::is_timing_notice(
        &messages[n - 2].content.to_text()
    ));
    assert_eq!(messages[n - 1].id, note.id);
    assert_eq!(messages[n - 1].content.to_text(), text(&note));
}

#[test]
fn compact_tool_is_mentioned_only_when_enabled() {
    // Without history_read the compact tool refuses every call, so the note
    // mustn't suggest it either.
    for tools in [vec![crate::session_history::TOOL_NAME], vec![COMPACT_TOOL]] {
        let (config, _) = harness(
            Setup {
                tools: tools.clone(),
                ..Default::default()
            },
            history(),
        );
        let note = note_at(&config, 190_000).unwrap();
        assert!(
            !text(&note).contains(COMPACT_TOOL),
            "{tools:?}: {}",
            text(&note)
        );
        assert!(text(&note).ends_with(GENTLE), "{tools:?}");
    }

    let (config, _) = harness(Setup::default(), history());
    let note = note_at(&config, 190_000).unwrap();
    assert!(text(&note).ends_with(&compact_line()));
}

#[test]
fn no_tool_results_means_no_ranking() {
    let (config, _) = harness(Setup::default(), vec![user("prompt-1", PROMPT)]);
    let note = note_at(&config, 190_000).unwrap();
    let text = text(&note);
    assert!(text.contains(
        "Tool results are about 0% of the context (approximate, estimated from their size)."
    ));
    assert!(!text.contains("Largest tool results"));
}

/// Producer contract (`docs/development/rendering.md`): the note this module
/// writes compacts to its own display form, not the truncated-first-line
/// fallback, so UI rendering notices if the wording drifts.
#[test]
fn producer_contract_compact_display_renders_context_size_notes() {
    let (config, _) = harness(Setup::default(), history());
    let first = note_at(&config, 190_000).unwrap();
    assert_eq!(
        harnx_core::runtime_note::compact_display(&text(&first)).as_deref(),
        Some("Context ~190,000 tokens · 1× notice threshold")
    );
    assert_eq!(
        harnx_core::runtime_note::known_summary(&text(&first)),
        harnx_core::runtime_note::compact_display(&text(&first))
    );
    let second = note_at(&config, 1_234_567).unwrap();
    assert_eq!(
        harnx_core::runtime_note::known_summary(&text(&second)),
        harnx_core::runtime_note::compact_display(&text(&second))
    );
    assert_eq!(
        harnx_core::runtime_note::compact_display(&text(&second)).as_deref(),
        Some("Context ~1,234,567 tokens · 6× notice threshold")
    );
}

#[test]
fn grouped_inserts_thousands_separators() {
    assert_eq!(grouped(0), "0");
    assert_eq!(grouped(999), "999");
    assert_eq!(grouped(1_000), "1,000");
    assert_eq!(grouped(190_000), "190,000");
    assert_eq!(grouped(1_234_567), "1,234,567");
}
