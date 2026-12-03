//! OpenTelemetry GenAI semantic-convention names shared by harnx's spans.
//!
//! Exported span names follow the convention (`chat {model}`,
//! `execute_tool {tool}`, `invoke_agent {agent}`) through `otel.name`, while
//! the Rust `tracing` span names (`llm_request`, `tool_call`, `agent_turn`)
//! stay as they are so `RUST_LOG` filters and `harnx.log` keep working.

/// `gen_ai.operation.name` values.
pub mod operation {
    pub const CHAT: &str = "chat";
    pub const EXECUTE_TOOL: &str = "execute_tool";
    pub const INVOKE_AGENT: &str = "invoke_agent";
}

/// A GenAI span name: `{operation} {target}`, or the bare operation when the
/// target is empty.
pub fn span_name(operation: &str, target: &str) -> String {
    let target = target.trim();
    if target.is_empty() {
        operation.to_string()
    } else {
        format!("{operation} {target}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn span_name_falls_back_to_the_bare_operation() {
        assert_eq!(span_name(operation::CHAT, "gpt-5"), "chat gpt-5");
        assert_eq!(span_name(operation::CHAT, ""), "chat");
        assert_eq!(span_name(operation::INVOKE_AGENT, "  "), "invoke_agent");
    }
}
