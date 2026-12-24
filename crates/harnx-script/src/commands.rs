//! Tool commands and discovery, independent of runtime admission and transport.

use std::{collections::BTreeMap, sync::Arc};

use async_trait::async_trait;
use serde_json::Value;

use crate::{
    cli_map::{parse_args, split_output_args, OutputFormat, UsageError},
    help, CancellationToken, ScriptCommand, ScriptCommandContext, ScriptCommandOutput,
};

mod discovery;
mod mapping;
pub(crate) mod render;
pub(crate) use discovery::unknown_command_message;
pub use mapping::OutputMapping;
// Shared MCP domain-error classification (PR3 round-2 review R6): the runtime
// executor uses the same detector and text extractor the command layer
// falls back to, so later error blocks can't be dropped in one layer and
// kept in the other.
pub use render::{error_text, is_mcp_error};
// Inner-call image forwarding records the marker a script sees for a media
// block with the renderer's own formatter and audience rule.
pub use render::{is_assistant_visible, media_block_marker};

/// A tool that reported an error, unless its mapping says otherwise.
const TOOL_ERROR_EXIT_CODE: i32 = 1;
/// The command was found but the script layer will not run it, as the shell
/// reports a file that exists and is not executable.
const MAY_NOT_RUN_EXIT_CODE: i32 = 126;
/// No such command, as in the shell.
const UNKNOWN_COMMAND_EXIT_CODE: i32 = 127;

/// The declaration subset needed for parsing and discovery. Names stay identical
/// to direct tool names; only property names become kebab-case flags.
#[derive(Clone, Debug)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub schema: Value,
    /// How the tool's structured result maps to stdout, stderr and exit status.
    pub output: Option<OutputMapping>,
    /// JSON Schema of the structured result, listed by `help <tool>`.
    pub output_schema: Option<Value>,
}

/// Admission stays with the embedder. All commands in a run share this executor,
/// so its concurrency and call-budget limits apply across pipes/background jobs.
#[async_trait]
pub trait InnerExecutor: Send + Sync {
    async fn call(&self, name: &str, args: Value, cancel: CancellationToken) -> CallOutcome;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RejectionKind {
    UnknownCommand,
    Other,
}

/// What a call needed from a person. A script has no way to ask for either.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PersonNeed {
    Approval,
    Input,
}

impl PersonNeed {
    /// The start of the message every language reports: `needs approval`.
    pub fn text(self) -> &'static str {
        match self {
            Self::Approval => "needs approval",
            Self::Input => "needs user input",
        }
    }
}

/// The advice for a tool that needs a person when the model can't call it
/// itself: suggesting a direct call would only cost it a failed one.
pub fn script_only_hint(tool: &str) -> String {
    format!("a script can't ask for it, and {tool} isn't one of your direct tools")
}

/// Success contains the raw provider payload (MCP CallToolResult or plain JSON),
/// not a serialized runtime ToolResult envelope. Fatal always stops the run.
#[derive(Clone, Debug)]
pub enum CallOutcome {
    Ok(Value),
    ToolError {
        message: String,
        partial_result: Option<Value>,
    },
    NeedsPerson {
        need: PersonNeed,
        /// Whether the model can call the tool itself, where it can ask.
        direct: bool,
    },
    Blocked {
        reason: String,
    },
    Rejected {
        reason: String,
        kind: RejectionKind,
    },
    Fatal {
        message: String,
    },
}

type Catalog = BTreeMap<String, ToolSpec>;

/// Register a fixed catalog plus `tools` and `help`. Duplicate names and names
/// reserved for discovery are errors, rather than silently replacing commands.
/// Tool names may override BashKit builtins, matching direct tool names exactly.
pub fn tool_commands(
    tools: Vec<ToolSpec>,
    executor: Arc<dyn InnerExecutor>,
) -> Result<Vec<Arc<dyn ScriptCommand>>, UsageError> {
    let mut catalog = Catalog::new();
    for tool in tools {
        validate_tool_command_name(&tool.name)?;
        let name = tool.name.clone();
        if catalog.insert(name.clone(), tool).is_some() {
            return Err(UsageError::new(format!("duplicate tool command {name:?}")));
        }
    }
    let catalog = Arc::new(catalog);
    let mut commands: Vec<Arc<dyn ScriptCommand>> = catalog
        .values()
        .map(|tool| {
            Arc::new(ToolCommand {
                tool: tool.clone(),
                executor: executor.clone(),
            }) as Arc<dyn ScriptCommand>
        })
        .collect();
    commands.extend(discovery::commands(catalog));
    Ok(commands)
}

struct ToolCommand {
    tool: ToolSpec,
    executor: Arc<dyn InnerExecutor>,
}

#[async_trait]
impl ScriptCommand for ToolCommand {
    fn name(&self) -> &str {
        &self.tool.name
    }

    async fn run(
        &self,
        args: &[String],
        stdin: Option<&[u8]>,
        ctx: ScriptCommandContext<'_>,
    ) -> Result<ScriptCommandOutput, String> {
        // Split the output-format flags first, then check for the standalone
        // `--help`, so `tool --help -o text` and `tool -o json --help` also
        // request help instead of a usage error (PR3 review N1). A tool
        // property named `help` remains usable with --help=VALUE or --json.
        let (args, format) = match split_output_args(&self.tool.schema, args) {
            Ok(parsed) => parsed,
            Err(error) => return Ok(failure(2, error.message)),
        };
        if args == ["--help"] {
            return Ok(ScriptCommandOutput {
                stdout: help::help(
                    &self.tool.name,
                    &self.tool.schema,
                    &self.tool.description,
                    self.tool.output.as_ref(),
                    self.tool.output_schema.as_ref(),
                ),
                ..Default::default()
            });
        }
        // Invalid UTF-8 stdin must remain invisible without --json -. Lossy
        // conversion would silently alter JSON string values when it is requested.
        let stdin = stdin.and_then(|bytes| std::str::from_utf8(bytes).ok());
        let args = match parse_args(&self.tool.schema, &args, stdin) {
            Ok(args) => args,
            Err(error) => return Ok(failure(2, error.message)),
        };
        let outcome = self.executor.call(&self.tool.name, args, ctx.cancel).await;
        self.outcome_output(outcome, format)
    }
}

impl ToolCommand {
    /// The tool's declared mapping is tried first; anything it cannot map
    /// renders as plain text or JSON.
    fn success(&self, value: &Value, format: Option<OutputFormat>) -> ScriptCommandOutput {
        let mapped = self
            .tool
            .output
            .as_ref()
            .and_then(|mapping| mapping::apply(&self.tool.name, mapping, value, format));
        match mapped {
            Some(mapped) => ScriptCommandOutput {
                stdout: mapped.stdout,
                stderr: mapped.stderr,
                exit_code: mapped.exit_code,
            },
            None => ScriptCommandOutput {
                stdout: render::output(value, format),
                ..Default::default()
            },
        }
    }

    /// Turns the executor's outcome into command output; a fatal outcome
    /// stops the run.
    fn outcome_output(
        &self,
        outcome: CallOutcome,
        format: Option<OutputFormat>,
    ) -> Result<ScriptCommandOutput, String> {
        let output = match outcome {
            CallOutcome::Ok(value) => {
                // MCP domain errors arrive over a successful transport. Don't
                // mistake arbitrary raw JSON `is_error` keys for engine status.
                if render::is_mcp_error(&value) {
                    failure(self.error_exit_code(), render::error_text(&value))
                } else {
                    self.success(&value, format)
                }
            }
            CallOutcome::ToolError {
                message,
                partial_result,
            } => {
                let mut output = failure(self.error_exit_code(), message);
                if let Some(partial) = partial_result {
                    output.stdout = render::output(&partial, format);
                }
                output
            }
            CallOutcome::NeedsPerson { need, direct } => failure(
                MAY_NOT_RUN_EXIT_CODE,
                needs_person(&self.tool.name, need, direct),
            ),
            CallOutcome::Blocked { reason } => {
                failure(MAY_NOT_RUN_EXIT_CODE, prefixed("blocked: ", &reason))
            }
            CallOutcome::Rejected {
                reason,
                kind: RejectionKind::UnknownCommand,
            } => failure(UNKNOWN_COMMAND_EXIT_CODE, reason),
            CallOutcome::Rejected { reason, .. } => {
                failure(MAY_NOT_RUN_EXIT_CODE, prefixed("rejected: ", &reason))
            }
            CallOutcome::Fatal { message } => return Err(message),
        };
        Ok(output)
    }

    fn error_exit_code(&self) -> i32 {
        self.tool
            .output
            .as_ref()
            .and_then(OutputMapping::error_exit)
            .unwrap_or(TOOL_ERROR_EXIT_CODE)
    }
}

fn needs_person(tool: &str, need: PersonNeed, direct: bool) -> String {
    let hint = if direct {
        "call it directly instead of from bash".to_string()
    } else {
        script_only_hint(tool)
    };
    format!("{}: {tool}; {hint}", need.text())
}

fn prefixed(prefix: &str, reason: &str) -> String {
    if reason.starts_with(prefix) {
        reason.to_string()
    } else {
        format!("{prefix}{reason}")
    }
}

fn failure(exit_code: i32, message: impl AsRef<str>) -> ScriptCommandOutput {
    ScriptCommandOutput {
        exit_code,
        stderr: format!("{}\n", message.as_ref().trim_end()),
        ..Default::default()
    }
}

fn is_disallowed_command_char(ch: char) -> bool {
    if ch == '/' {
        return true;
    }
    if ch.is_whitespace() {
        return true;
    }
    ch.is_control()
}

fn validate_tool_command_name(name: &str) -> Result<(), UsageError> {
    if name.is_empty() {
        return Err(invalid_tool_command_error(name));
    }
    if matches!(name, "tools" | "help") {
        return Err(invalid_tool_command_error(name));
    }
    if name.chars().any(is_disallowed_command_char) {
        return Err(invalid_tool_command_error(name));
    }
    Ok(())
}

fn invalid_tool_command_error(name: &str) -> UsageError {
    UsageError::new(format!("invalid or reserved tool command name {name:?}"))
}

#[cfg(test)]
mod tests;
