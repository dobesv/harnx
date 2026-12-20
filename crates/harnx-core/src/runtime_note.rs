//! Structured identity for runtime-authored context notes.
//!
//! Replay synthesizes user-role context notes from control events (sub-agent
//! starts, cancels) so the model sees them in conversation order. Those notes
//! are not prompts: nobody admitted them, and they must never be folded as
//! new input or treated as pending work. Before this module existed the
//! in-memory notes carried no id, so a compaction re-log persisted them as
//! plain ID-less user rows that looked exactly like prompts to every
//! admission check — the source of "injected user row has no admission
//! identity" failures on sessions that compacted mid-turn (issue #2493).
//!
//! Synthesized notes now carry a `runtime-note-v1-<uuid>` message id. The id
//! is assigned by worker-internal synthesis, and prompt admission reserves the
//! prefix ([`is_reserved_message_id`]), so within harnx's own append paths the
//! prefix is a provenance marker that survives compaction's verbatim re-log.
//!
//! The classifier does not authenticate: a principal that can already publish
//! raw records to a session log can forge a runtime-note id and hide its row
//! from prompt admission and pending-input checks (its content still replays
//! into model history). Such a principal can already inject history under
//! ordinary ids, so this adds stealth, not capability; raw-log publishers are
//! trusted, the same model as the timing-notice id.
//!
//! # Why no text-prefix fallback
//!
//! Only the structured id classifies a row as a runtime note. The
//! human-readable `[Runtime note]` prefix is deliberately NOT trusted as
//! provenance: user-authored prompts may legitimately start with it, and the
//! repository's timing-notice tests pin the invariant that a prompt merely
//! mimicking a reserved marker stays executable (see
//! `timing_non_executable_tests`). Legacy ID-less note rows written by the
//! pre-identity compaction bug therefore still fail closed at admission
//! verification instead of being silently skipped.

/// Prefix of the human-readable runtime-note text. Never used as a
/// classification signal — see the module docs.
pub const RUNTIME_NOTE_PREFIX: &str = "[Runtime note] ";

/// Prefix of the structured message id assigned to synthesized runtime notes.
pub const RUNTIME_NOTE_ID_PREFIX: &str = "runtime-note-v1-";

/// Prefix of the structured message id for hook-added context rows
/// (`Input::hook_context`, issue #2198). Event hooks add context that must
/// reach the next model request and the transcript, but it is not a prompt:
/// nobody submitted or admitted it. The reserved id gives the row a durable
/// non-prompt identity that survives compaction's verbatim re-log and keeps
/// it out of every executable-prompt check (fold, admission verification,
/// queued-input reconstruction, prompt selection) the same way a runtime
/// note is. It also serves as provenance: a row with this id was written by
/// a lifecycle event hook, not a client (review F14).
///
/// The event that produced the context is not encoded in the id: context
/// from SessionStart and UserPromptSubmit hooks accumulates into one row
/// per round (`Input::push_hook_context`), so there is no single event to
/// name.
pub const HOOK_CONTEXT_ID_PREFIX: &str = "hook-context-v1-";

/// Fresh identity for a synthesized runtime note. Unique per note: two
/// identical cancel notes in one session are separate context rows.
pub fn new_runtime_note_message_id() -> String {
    format!("{RUNTIME_NOTE_ID_PREFIX}{}", uuid::Uuid::new_v4())
}

/// Whether a message id was minted by runtime-note synthesis.
pub fn is_runtime_note_message_id(id: &str) -> bool {
    id.starts_with(RUNTIME_NOTE_ID_PREFIX)
}

/// Fresh identity for a hook-added context row. Unique per row.
pub fn new_hook_context_message_id() -> String {
    format!("{HOOK_CONTEXT_ID_PREFIX}{}", uuid::Uuid::new_v4())
}

/// Whether a message id marks a hook-added context row.
pub fn is_hook_context_message_id(id: &str) -> bool {
    id.starts_with(HOOK_CONTEXT_ID_PREFIX)
}

/// Prefix of the message id on the user row a stop-hook or pending-context
/// resume logs for its new round. That row is a prompt in every other sense
/// (it is executable and reaches the model), so the prefix is deliberately NOT a
/// runtime-context or reserved id. It has two readers, both about the
/// compaction count (`max_compactions_without_input`): the row resumes a turn
/// rather than bringing outside input, so session replay must not restart the
/// count there, and the NATS worker's fold of new input skips the row when it
/// carries a fence token (the worker's own fenced append) so the running turn
/// doesn't mistake it for input waiting behind it.
///
/// A client that submits a prompt under this prefix only stops replay from
/// restarting the count at that prompt, so a rebuilt count can come out
/// higher than live, never lower. Its row is unfenced, so the worker still
/// treats it as a prompt.
pub const TURN_RESUME_ID_PREFIX: &str = "turn-resume-v1-";

/// Fresh identity for a turn-resume user row. Unique per row.
pub fn new_turn_resume_message_id() -> String {
    format!("{TURN_RESUME_ID_PREFIX}{}", uuid::Uuid::new_v4())
}

/// Whether a message id marks a turn-resume user row.
pub fn is_turn_resume_message_id(id: &str) -> bool {
    id.starts_with(TURN_RESUME_ID_PREFIX)
}

/// Whether a durable user row's id marks hook-added context rather than an
/// executable prompt. Structured id only — see the module docs for why the
/// text is not a signal.
pub fn is_hook_context_id(id: Option<&str>) -> bool {
    id.is_some_and(is_hook_context_message_id)
}

/// Whether a durable user row's id marks it as runtime-authored context —
/// a replay-synthesized note or hook-added context — rather than an
/// executable prompt. Every executable-prompt classifier should use this so
/// new runtime-context identities are excluded everywhere at once.
pub fn is_runtime_context_id(id: Option<&str>) -> bool {
    is_runtime_note_id(id) || is_hook_context_id(id)
}

/// Whether a durable user row is runtime-authored context rather than an
/// executable prompt. Structured id only — see the module docs for why the
/// text prefix is not a signal.
pub fn is_runtime_note_id(id: Option<&str>) -> bool {
    id.is_some_and(is_runtime_note_message_id)
}

/// Whether a caller-supplied message id collides with a reserved structured
/// identity. Admission entry points that accept caller ids must reject these:
/// a prompt admitted under a reserved prefix would be silently skipped by
/// every executable-prompt check. Internal compaction re-logs copy ids
/// verbatim and never pass through admission, so they are unaffected.
pub fn is_reserved_message_id(id: &str) -> bool {
    is_runtime_note_message_id(id)
        || is_hook_context_message_id(id)
        || id.starts_with(crate::timing_identity::TIMING_MESSAGE_ID_PREFIX)
}

/// Id prefix of a context-size note, a subtype of the runtime-note namespace
/// so every reader that skips runtime context skips these too.
pub const CONTEXT_SIZE_NOTE_ID_PREFIX: &str = "runtime-note-v1-context-size-";

/// First words of a context-size note's text after [`RUNTIME_NOTE_PREFIX`].
pub const CONTEXT_SIZE_NOTE_HEADER: &str = "Context size: about ";

/// Deterministic id of the context-size note for `multiple` of the notice
/// threshold in compaction `epoch`. `epoch` must not contain `-`.
pub fn context_size_note_id(epoch: &str, multiple: u64) -> String {
    format!("{CONTEXT_SIZE_NOTE_ID_PREFIX}{epoch}-{multiple}")
}

/// The `(epoch, multiple)` a context-size note id names.
pub fn parse_context_size_note_id(id: &str) -> Option<(&str, u64)> {
    let (epoch, multiple) = id
        .strip_prefix(CONTEXT_SIZE_NOTE_ID_PREFIX)?
        .rsplit_once('-')?;
    Some((epoch, multiple.parse().ok()?))
}

/// Whether a user-role row is a prompt someone submitted, as opposed to
/// runtime context: a valid timing notice or a row with a runtime-note or
/// hook-context id. Decisions that react to new user input (pending-input
/// signals, activation coverage, compaction coalescing, turn boundaries)
/// share this so a new kind of runtime context is excluded everywhere at
/// once. The `[Runtime note]` text alone never classifies a row.
pub fn is_executable_user_prompt(
    id: Option<&str>,
    role: &crate::message::MessageRole,
    content: &crate::message::MessageContent,
) -> bool {
    role.is_user()
        && !is_runtime_context_id(id)
        && !crate::timing_identity::is_timing_notice(&content.to_text())
}

/// Compact one-line display form of a runtime note, for UI rendering.
/// Returns `None` for text that is not a runtime note.
///
/// Every `[Runtime note]` kind gets a short line: timing notices become
/// `⏱ 526m 40s elapsed · 913m 19s left of 1440m`, sub-agent starts, turn
/// interruptions and compaction summaries get a short phrase, and an unknown
/// note falls back to a truncated first line. The raw text still reaches the
/// model unchanged; only UI rendering uses this.
///
/// Tradeoff for callers: unlike the id-based checks above, this classifies by
/// content. The no-text-prefix rule in the module docs exists to protect
/// admission and execution decisions, where a lookalike prompt must stay
/// executable — rendering is not such a decision, so a user prompt that
/// mimics this format still executes and still reaches the model verbatim.
/// What it loses is display fidelity only: it renders as a dim one-liner
/// (multi-line bodies truncate to the first line) with no markdown-link rows
/// and no edit/rewind affordances. Callers that have the durable message id
/// should classify id-first and treat non-reserved ids as prompts (the TUI
/// history-replay path does this); id-less callers — live user events carry
/// only content — must accept the tradeoff above.
pub fn compact_display(text: &str) -> Option<String> {
    if let Some(timing) = crate::timing_identity::compact_timing_display(text) {
        return Some(timing);
    }
    let body = text.strip_prefix(RUNTIME_NOTE_PREFIX)?;
    Some(compact_prose(body))
}

/// Display-only classification using the original, not normalized, message ID.
/// The legacy receipt exception applies only to originally ID-less user rows.
/// Never use this Web presentation policy for admission or execution.
pub fn is_display_runtime_note(
    id: Option<&str>,
    role: &crate::message::MessageRole,
    content: &crate::message::MessageContent,
) -> bool {
    role.is_user()
        && match id {
            Some(id) => {
                is_runtime_note_message_id(id)
                    || id.starts_with(crate::timing_identity::TIMING_MESSAGE_ID_PREFIX)
            }
            None => crate::timing_identity::is_timing_notice(&content.to_text()),
        }
}

/// Known compact label, without the arbitrary-first-line fallback of
/// [`compact_display`]. This does not classify provenance or limit label length;
/// Web callers must do both separately. Unknown or malformed text stays generic.
pub fn known_summary(text: &str) -> Option<String> {
    if text.starts_with(crate::timing_identity::TIMING_HEADER) {
        return crate::timing_identity::known_timing_display(text);
    }
    let body = text.strip_prefix(RUNTIME_NOTE_PREFIX)?;
    validate_subagent_summary(body)?;
    validate_context_size_summary(body)?;
    compact_known_prose(body)
}

fn validate_subagent_summary(body: &str) -> Option<()> {
    if let Some(rest) = body.strip_prefix("Started sub-agent '") {
        let (agent, session) = rest.split_once("' in session ")?;
        let session = session.strip_suffix('.')?;
        if agent.is_empty() || session.is_empty() || body.chars().any(char::is_control) {
            return None;
        }
    }
    Some(())
}

fn validate_context_size_summary(body: &str) -> Option<()> {
    if let Some(rest) = body.strip_prefix(CONTEXT_SIZE_NOTE_HEADER) {
        let first = rest.lines().next()?;
        let (tokens, rest) = first.split_once(" tokens in use, past ")?;
        let (multiple, threshold) = rest.split_once("× the ")?;
        let threshold = threshold.strip_suffix("-token notice threshold.")?;
        let numeric = |value: &str| {
            !value.is_empty()
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || byte == b',')
        };
        if !numeric(tokens) || !numeric(multiple) || !numeric(threshold) {
            return None;
        }
    }
    Some(())
}

/// Compact form of a non-timing runtime note (the prefix is already stripped).
fn compact_prose(body: &str) -> String {
    compact_known_prose(body).unwrap_or_else(|| truncated_first_line(body))
}

fn compact_known_prose(body: &str) -> Option<String> {
    if let Some(rest) = body.strip_prefix("Started sub-agent '") {
        if let Some((agent, tail)) = rest.split_once("' in session ") {
            let session_id = tail.strip_suffix('.').unwrap_or(tail);
            return Some(format!(
                "Sub-agent '{agent}' started (session {session_id})"
            ));
        }
    }
    if body.starts_with("The user interrupted this turn") {
        return Some("Turn interrupted; incomplete tool calls cancelled".to_string());
    }
    if let Some(compact) = compact_context_size(body) {
        return Some(compact);
    }
    if body.strip_prefix("Earlier conversation summary:").is_some() {
        return Some("Earlier conversation summary".to_string());
    }
    None
}

/// `Context size: about 190,000 tokens in use, past 1× the 180,000-token
/// notice threshold.` becomes `Context ~190,000 tokens · 1× notice threshold`.
fn compact_context_size(body: &str) -> Option<String> {
    let rest = body
        .lines()
        .next()?
        .strip_prefix(CONTEXT_SIZE_NOTE_HEADER)?;
    let (tokens, rest) = rest.split_once(" tokens in use, past ")?;
    let (multiple, _) = rest.split_once("× the ")?;
    Some(format!(
        "Context ~{tokens} tokens · {multiple}× notice threshold"
    ))
}

/// First line of an unrecognized note, cut to a display-friendly length.
fn truncated_first_line(body: &str) -> String {
    const MAX_CHARS: usize = 80;
    let first = body.lines().next().unwrap_or("");
    if first.chars().count() <= MAX_CHARS {
        return first.to_string();
    }
    let mut truncated: String = first.chars().take(MAX_CHARS).collect();
    truncated.push('…');
    truncated
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structured_id_is_recognized_regardless_of_text() {
        let id = new_runtime_note_message_id();
        assert!(is_runtime_note_message_id(&id));
        assert!(is_runtime_note_id(Some(&id)));
    }

    #[test]
    fn every_generated_id_is_unique() {
        let a = new_runtime_note_message_id();
        let b = new_runtime_note_message_id();
        assert_ne!(a, b);
    }

    #[test]
    fn hook_context_ids_classify_as_runtime_context() {
        let id = new_hook_context_message_id();
        assert_ne!(id, new_hook_context_message_id());
        assert!(is_hook_context_id(Some(&id)));
        assert!(is_runtime_context_id(Some(&id)));
        // Runtime notes keep classifying through the shared helper.
        assert!(is_runtime_context_id(Some(&new_runtime_note_message_id())));
        // Ordinary and ID-less rows stay executable prompts.
        assert!(!is_runtime_context_id(Some("admitted-prompt")));
        assert!(!is_runtime_context_id(None));
    }

    #[test]
    fn other_ids_and_idless_rows_are_not_runtime_notes() {
        // Admitted prompts carry admission ids; a user prompt that happens to
        // start with the note prefix keeps its id and stays executable.
        let admitted = uuid::Uuid::new_v4().to_string();
        assert!(!is_runtime_note_id(Some(&admitted)));
        // ID-less rows are never classified by text, matching the repo
        // invariant that reserved-prefix lookalikes stay executable.
        assert!(!is_runtime_note_id(None));
    }

    #[test]
    fn reserved_ids_cover_runtime_note_and_timing_prefixes() {
        assert!(is_reserved_message_id(&new_runtime_note_message_id()));
        assert!(is_reserved_message_id(&new_hook_context_message_id()));
        assert!(is_reserved_message_id("timing-v1-abc123"));
        // Ordinary caller ids (uuids) stay admissible.
        assert!(!is_reserved_message_id(&uuid::Uuid::new_v4().to_string()));
        // The human-readable note prefix in an id is not reserved by itself.
        assert!(!is_reserved_message_id(RUNTIME_NOTE_PREFIX.trim_end()));
    }

    #[test]
    fn turn_resume_rows_stay_executable_prompts() {
        let id = new_turn_resume_message_id();
        assert!(is_turn_resume_message_id(&id));
        assert!(!is_reserved_message_id(&id));
        assert!(!is_runtime_context_id(Some(&id)));
        assert!(is_executable_user_prompt(
            Some(&id),
            &crate::message::MessageRole::User,
            &crate::message::MessageContent::Text("keep going".into()),
        ));
        assert!(!is_turn_resume_message_id(
            &uuid::Uuid::new_v4().to_string()
        ));
    }

    #[test]
    fn non_notes_have_no_compact_form() {
        assert_eq!(compact_display("What is the capital of France?"), None);
        assert_eq!(compact_display(""), None);
        assert_eq!(compact_display("[Runtime note]"), None);
        // Missing trailing space: not the note prefix, so not a note.
        assert_eq!(compact_display("[Runtime note]no space"), None);
    }

    #[test]
    fn timing_notice_compacts_to_elapsed_and_remaining() {
        let text = "[Runtime note] ⏱ v1 {\"version\":\"v1\",\"origin\":\"2026-11-12T20:40:32Z\",\
\"invocation_id\":\"ca615ba5\",\"coverage\":1,\"highest_elapsed_bucket\":35} | \
start: 2026-11-12T20:40:32Z, current: 2026-11-13T05:27:12Z, elapsed: 526m 40s, \
deadline: 2026-11-13T20:40:32Z, remaining: 913m 19s, budget: 1440m";
        assert_eq!(
            compact_display(text).as_deref(),
            Some("⏱ 526m 40s elapsed · 913m 19s left of 1440m")
        );
    }

    #[test]
    fn timing_notice_without_deadline_compacts_to_elapsed_only() {
        let text = "[Runtime note] ⏱ v1 {\"version\":\"v1\",\"origin\":\"2026-11-13T06:00:00Z\",\
\"invocation_id\":\"inv\",\"coverage\":1,\"highest_elapsed_bucket\":0} | \
start: 2026-11-13T06:00:00Z, current: 2026-11-13T06:10:00Z, elapsed: 10m";
        assert_eq!(compact_display(text).as_deref(), Some("⏱ 10m elapsed"));
    }

    #[test]
    fn timing_notice_thresholds_survive_compacting() {
        let build = |coverage: u32| {
            format!(
                "[Runtime note] ⏱ v1 {{\"version\":\"v1\",\"origin\":\"2026-11-13T06:00:00Z\",\
\"invocation_id\":\"inv\",\"coverage\":{coverage},\"highest_elapsed_bucket\":2}} | \
start: 2026-11-13T06:00:00Z, current: 2026-11-13T18:00:00Z, elapsed: 720m, \
deadline: 2026-11-14T06:00:00Z, remaining: 720m, budget: 1440m"
            )
        };
        // Coverage bitmask: 1 = initial, 2 = 50%, 4 = 75%, 8 = 90%.
        assert_eq!(
            compact_display(&build(1 | 2)).as_deref(),
            Some("⏱ 720m elapsed · 720m left of 1440m · 50% threshold passed")
        );
        assert_eq!(
            compact_display(&build(1 | 2 | 4)).as_deref(),
            Some("⏱ 720m elapsed · 720m left of 1440m · 75% threshold passed")
        );
        assert_eq!(
            compact_display(&build(1 | 2 | 4 | 8)).as_deref(),
            Some("⏱ 720m elapsed · 720m left of 1440m · 90% threshold passed")
        );
    }

    #[test]
    fn sub_agent_start_note_compacts() {
        let text = "[Runtime note] Started sub-agent 'pantheon/plato' in session child-direct.";
        assert_eq!(
            compact_display(text).as_deref(),
            Some("Sub-agent 'pantheon/plato' started (session child-direct)")
        );
    }

    #[test]
    fn cancel_note_compacts() {
        let text = "[Runtime note] The user interrupted this turn. Incomplete tool calls above were cancelled.";
        assert_eq!(
            compact_display(text).as_deref(),
            Some("Turn interrupted; incomplete tool calls cancelled")
        );
    }

    #[test]
    fn compaction_summary_note_compacts_without_summary_body() {
        let text =
            "[Runtime note] Earlier conversation summary:\n\nPRIOR WORK SUMMARY line one\nline two";
        assert_eq!(
            compact_display(text).as_deref(),
            Some("Earlier conversation summary")
        );
    }

    #[test]
    fn context_size_note_ids_round_trip_and_classify_as_runtime_context() {
        let id = context_size_note_id("0123abcd", 3);
        assert_eq!(id, "runtime-note-v1-context-size-0123abcd-3");
        assert_eq!(parse_context_size_note_id(&id), Some(("0123abcd", 3)));
        assert!(is_runtime_context_id(Some(&id)));
        assert!(is_reserved_message_id(&id));
        assert_eq!(
            parse_context_size_note_id(&new_runtime_note_message_id()),
            None
        );
        assert_eq!(
            parse_context_size_note_id("runtime-note-v1-context-size-0-x"),
            None
        );
    }

    #[test]
    fn executable_prompt_classifier_uses_ids_not_note_text() {
        use crate::message::{MessageContent, MessageRole};
        let lookalike = MessageContent::Text(
            "[Runtime note] Context size: about 190,000 tokens in use, past 1× the \
180,000-token notice threshold."
                .into(),
        );
        let note_id = context_size_note_id("0", 1);
        assert!(!is_executable_user_prompt(
            Some(&note_id),
            &MessageRole::User,
            &lookalike
        ));
        assert!(is_executable_user_prompt(
            Some("admitted"),
            &MessageRole::User,
            &lookalike
        ));
        assert!(is_executable_user_prompt(
            None,
            &MessageRole::User,
            &lookalike
        ));
        assert!(!is_executable_user_prompt(
            None,
            &MessageRole::Assistant,
            &lookalike
        ));
    }

    #[test]
    fn context_size_note_compacts_to_tokens_and_multiple() {
        let text = "[Runtime note] Context size: about 190,000 tokens in use, past 1× the \
180,000-token notice threshold.\nThresholds: ...";
        assert_eq!(
            compact_display(text).as_deref(),
            Some("Context ~190,000 tokens · 1× notice threshold")
        );
    }

    #[test]
    fn unknown_note_falls_back_to_truncated_first_line() {
        let short = "[Runtime note] Some future note kind.";
        assert_eq!(
            compact_display(short).as_deref(),
            Some("Some future note kind.")
        );

        let long_first_line = format!("[Runtime note] {}", "x".repeat(100));
        let compact = compact_display(&long_first_line).expect("compact form");
        assert_eq!(compact.chars().count(), 81);
        assert!(compact.ends_with('…'));
        // Only the first line is kept, even when more lines follow.
        let multi_line = "[Runtime note] first line of an unknown note\nsecond line";
        assert_eq!(
            compact_display(multi_line).as_deref(),
            Some("first line of an unknown note")
        );
    }
}

#[cfg(test)]
mod web_tests;
