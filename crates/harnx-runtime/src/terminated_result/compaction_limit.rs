//! Compaction-limit terminal: the turn stopped because the session compacted
//! `max_compactions_without_input` times since the last outside input.
//!
//! Like the budget terminal, the machine-readable payload is a trailing marker
//! found with `rfind`, so it survives `anyhow` context wrapping such as the one
//! `agent_loop::overflow::call` adds around recovery errors.

use serde::Deserialize;

/// Prefix for compaction-limit terminal error messages.
///
/// **Invariant:** this constant and [`parse_compaction_limit_terminal`] are the
/// sole recognizers for compaction-limit terminals.
const COMPACTION_LIMIT_TERMINAL_PREFIX: &str = "harnx:compaction_limit ";

/// Worker-side stop raised before a model call once the session's compaction
/// count since the last outside input reaches the configured limit.
pub(crate) fn compaction_limit_error(limit: u64, compactions: u64) -> anyhow::Error {
    anyhow::anyhow!(
        "Stopped: the session compacted {compactions} times without new input (limit {limit}); \
         send another message to continue. {}",
        compaction_limit_terminal_message(limit, compactions)
    )
}

/// Machine-readable payload persisted when a turn hits the compaction limit.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
pub struct CompactionLimitTerminal {
    pub limit: u64,
    pub compactions: u64,
}

/// Opening sentence of a synthesized compaction-limit result. `None` (details
/// missing from the inputs) still names the reason, without the numbers.
pub(super) fn explanation(terminal: Option<&CompactionLimitTerminal>) -> String {
    match terminal {
        Some(terminal) => format!(
            "The invocation was stopped because the session compacted its context {} times \
             since the last outside input (limit {}).",
            terminal.compactions, terminal.limit
        ),
        None => "The invocation was stopped because the session compacted its context too \
                 many times since the last outside input."
            .to_owned(),
    }
}

/// Retry hint for a compaction-limit result: new input lets the agent continue.
pub(super) fn retry_hint(terminal: Option<&CompactionLimitTerminal>, session_id: &str) -> String {
    let paused = match terminal {
        Some(terminal) => format!(
            "The agent paused after {} compactions without new input (limit {}).",
            terminal.compactions, terminal.limit
        ),
        None => "The agent paused after too many compactions without new input.".to_owned(),
    };
    format!(
        "{paused} Send another message to session id `{session_id}` to let it continue from its \
         compacted context."
    )
}

/// Build the exact marker consumed by [`parse_compaction_limit_terminal`].
pub fn compaction_limit_terminal_message(limit: u64, compactions: u64) -> String {
    format!("{COMPACTION_LIMIT_TERMINAL_PREFIX}{{\"limit\":{limit},\"compactions\":{compactions}}}")
}

/// Parse a compaction-limit terminal from (possibly context-wrapped) error text.
pub fn parse_compaction_limit_terminal(message: &str) -> Option<CompactionLimitTerminal> {
    let prefix_start = message.rfind(COMPACTION_LIMIT_TERMINAL_PREFIX)?;
    let payload = &message[prefix_start + COMPACTION_LIMIT_TERMINAL_PREFIX.len()..];
    serde_json::from_str(payload).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compaction_limit_error_round_trips() {
        let rendered = compaction_limit_error(3, 4).to_string();
        assert!(rendered.starts_with("Stopped: the session compacted 4 times"));
        assert_eq!(
            parse_compaction_limit_terminal(&rendered),
            Some(CompactionLimitTerminal {
                limit: 3,
                compactions: 4
            })
        );
    }

    #[test]
    fn malformed_compaction_limit_terminal_is_rejected() {
        assert_eq!(
            parse_compaction_limit_terminal(&format!("{COMPACTION_LIMIT_TERMINAL_PREFIX}nope")),
            None
        );
        assert_eq!(parse_compaction_limit_terminal("worker failed"), None);
    }
}
