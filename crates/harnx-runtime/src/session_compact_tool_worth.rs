//! Whether an agent's compact call is worth running now: the tools it needs
//! are selected, the context is big enough, and compacting would free enough.

use super::{refuse, MIN_RECLAIM_DIVISOR, TOOL_NAME};
use crate::agent_loop::compaction::{hard_threshold, request_tokens};
use crate::config::{Config, GlobalConfig};
use harnx_core::tool::ToolError;

/// Refuse unless the agent's tool selection includes this tool and
/// `harnx_agent_session_history_read`. The provider is registered for every
/// agent, so this check is what keeps the tool opt-in: a call to it from an
/// agent that didn't select it (a guessed name, or a stale tool list) must not
/// compact anything.
fn check_tools_selected(input: &crate::config::input::Input) -> Result<(), ToolError> {
    let selected = |name: &str| {
        input
            .resolved_tools
            .as_deref()
            .unwrap_or_default()
            .iter()
            .any(|tool| tool.name == name)
    };
    if !selected(TOOL_NAME) {
        return Err(refuse(format!(
            "{TOOL_NAME} isn't enabled for this agent; add it to the agent's use_tools to use it"
        )));
    }
    let history = crate::session_history::TOOL_NAME;
    if !selected(history) {
        return Err(refuse(format!(
            "{TOOL_NAME} needs `{history}` enabled for this agent: after compaction it's how \
your notes are read back if the kept call is missing. Add it to the agent's use_tools."
        )));
    }
    Ok(())
}

/// Refuse when compacting now would free little: the context is under half
/// the soft threshold (or of the hard one when no soft threshold is set), or
/// what compaction would free is under a fifth of the request.
pub(super) fn check_worth_compacting(
    config: &GlobalConfig,
    protected_from: usize,
    notes_call_id: Option<&str>,
) -> Result<(), ToolError> {
    let (tokens, threshold) = measure_context(config)?;
    check_context_size(tokens, threshold)?;
    let reclaim = Config::compaction_reclaim(config, protected_from, notes_call_id)
        .map_err(ToolError::Recoverable)?;
    check_reclaim(tokens, reclaim)
}

/// The request's tokens as it stands, and the threshold (name, tokens) the
/// size is judged against.
fn measure_context(config: &GlobalConfig) -> Result<(usize, (&'static str, usize)), ToolError> {
    let mut input = crate::config::input::from_str(config, "", None);
    // The config knows the configured model; after a fallback the next
    // request goes to the model that made this call.
    let answering = config
        .read()
        .session
        .as_ref()
        .map(|session| session.answering_model().clone());
    if let Some(model) = answering {
        input.agent_mut().set_model(model);
    }
    // A tool continuation: the session's messages are the request as it stands.
    input.tool_calls = Some(harnx_core::message::MessageContentToolCalls::new(
        Vec::new(),
        String::new(),
        None,
    ));
    let hard = hard_threshold(config, &mut input)
        .ok_or_else(|| refuse("there's no session to compact".into()))?;
    check_tools_selected(&input)?;
    let (tokens, _) = request_tokens(config, &input).map_err(ToolError::Recoverable)?;
    let threshold = input
        .agent()
        .compact_notice_tokens()
        .map_or(("compaction", hard), |soft| ("notice", soft));
    Ok((tokens, threshold))
}

fn check_context_size(tokens: usize, (name, base): (&str, usize)) -> Result<(), ToolError> {
    if tokens < base / 2 {
        return Err(refuse(format!(
            "context is about {tokens} tokens, well under the {base}-token {name} threshold; \
compacting now would free little. Keep working."
        )));
    }
    Ok(())
}

fn check_reclaim(tokens: usize, (dropped, freed): (usize, usize)) -> Result<(), ToolError> {
    if freed == 0 || freed.saturating_mul(MIN_RECLAIM_DIVISOR) < tokens {
        return Err(refuse(format!(
            "compacting now would free about {freed} of {tokens} tokens ({dropped} \
messages dropped); what's left is mostly kept prompts and recent work. Keep working."
        )));
    }
    Ok(())
}
