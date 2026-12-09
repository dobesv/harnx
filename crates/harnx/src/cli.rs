use anyhow::Result;
use clap::{Args, Parser, Subcommand};
use harnx_runtime::config::SessionFormat;
use std::path::PathBuf;

mod stdin_prompt;

mod compaction_selector;
pub use compaction_selector::CompactionSelector;
mod credentials_args;
mod delete_args;
mod interact_args;
mod script_usage_args;
mod surface_args;
mod validate_args;
pub use credentials_args::{CredentialsArgs, CredentialsSubcommands};
pub use delete_args::{
    DeleteArgs, DeleteExpiredSessionsArgs, DeleteOrphanStreamsArgs, DeleteSessionArgs,
    DeleteSubcommands,
};
pub use interact_args::*;
pub use script_usage_args::InfoScriptUsageArgs;
pub use surface_args::*;
pub use validate_args::{OutputFormat, ToolsMode, ValidateArgs};

#[derive(Parser, Debug)]
#[command(
    author,
    version,
    about,
    long_about = None
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Commands>,
    /// Select a LLM model
    #[clap(short, long, global = true, hide = true)]
    pub model: Option<String>,
    /// Use the system prompt
    #[clap(long, global = true, hide = true)]
    pub prompt: Option<String>,
    /// Start or join a session
    #[clap(short = 's', long, global = true, hide = true, requires = "agent")]
    pub session: Option<Option<String>>,
    /// Ensure the session is empty
    #[clap(long, global = true, hide = true)]
    pub empty_session: bool,
    /// Start a agent
    #[clap(short = 'a', long, global = true, hide = true)]
    pub agent: Option<String>,
    /// Set agent variable pairs (format: --agent-variable key value or -x key value); can be repeated
    #[clap(short = 'x', long, value_names = ["KEY", "VALUE"], num_args = 2, action = clap::ArgAction::Append, global = true, hide = true)]
    pub agent_variable: Vec<String>,
    /// Use the RAG
    #[clap(short = 'r', long, global = true, hide = true)]
    pub rag: Option<String>,
    /// Rebuild the RAG to sync document changes
    #[clap(long, global = true, hide = true)]
    pub rebuild_rag: bool,
    /// File to include with the message
    #[clap(short, long, value_name = "FILE", global = true, hide = true)]
    pub file: Vec<String>,
    /// Highlight code with provided theme
    #[clap(long, global = true, hide = true)]
    pub code_theme: Option<String>,
    /// Light theme for markdown rendering
    #[clap(long, global = true, hide = true)]
    pub light_theme: bool,
    /// Execute macro command(s) from config by name
    #[clap(long = "macro", value_name = "NAME", global = true, hide = true)]
    pub macro_name: Option<String>,
    /// Disable streaming output
    #[clap(long, global = true, hide = true)]
    pub no_stream: bool,
    /// Print only the final response in non-interactive mode
    #[clap(long, global = true, hide = true)]
    pub final_only: bool,
    /// Maximum one-shot invocation duration in seconds (0 or unset means no limit)
    #[clap(long, value_name = "SECONDS", global = true)]
    pub timeout_secs: Option<u64>,
    /// Maximum budgeted tokens for one-shot invocation (0 or unset means unlimited)
    #[clap(long, value_name = "TOKENS", global = true)]
    pub token_budget: Option<u64>,
    /// Display the message without sending it
    #[clap(long, global = true, hide = true)]
    pub dry_run: bool,
    /// Display internal info
    #[clap(long, global = true, hide = true)]
    pub info: bool,
    /// Sync models updates
    #[clap(long, global = true, hide = true)]
    pub sync_models: bool,
    /// List all available chat models
    #[clap(long, global = true, hide = true)]
    pub list_models: bool,
    /// List all agents
    #[clap(long, global = true, hide = true)]
    pub list_agents: bool,
    /// List agents available for direct interaction (excludes subagent and compaction roles)
    #[clap(long, global = true, hide = true)]
    pub list_assistant_agents: bool,
    /// List all RAGs
    #[clap(long, global = true, hide = true)]
    pub list_rags: bool,
    /// List all macros
    #[clap(long, global = true, hide = true)]
    pub list_macros: bool,
    /// Enable tools or toolsets for this session (can be repeated, also accepts toolset names)
    #[clap(
        short = 't',
        long = "tool",
        value_name = "TOOL",
        global = true,
        hide = true
    )]
    pub tool: Vec<String>,
    /// Input text after an explicit `--` separator
    #[clap(last = true, hide = true)]
    text: Vec<String>,
}

#[derive(Subcommand, Debug, PartialEq, Eq)]
pub enum Commands {
    /// Run a non-interactive prompt
    Prompt(PromptArgs),
    /// Inspect harnx state
    Info(InfoArgs),
    /// Dump resources
    Dump(DumpArgs),
    /// Open resources in the system application
    Open(OpenArgs),
    /// Delete resources
    Delete(DeleteArgs),
    /// List resources
    List(ListArgs),
    /// Call tools directly
    Call(CallArgs),
    /// Inspect or answer a session's pending interactions
    Interact(InteractArgs),
    /// Inspect a session's published surfaces or act on one
    Surface(SurfaceArgs),
    /// List, connect or disconnect your tool-server credentials
    ///
    /// Secrets are never entered here: `connect` prints a link you complete
    /// in a browser.
    Credentials(CredentialsArgs),
    /// Compact session logs to reduce history size.
    ///
    /// Blocks until compaction finishes and streams progress. A "nothing to compact"
    /// result is normal and reported as success (exit 0).
    Compact(CompactArgs),
    /// Check a config directory or package without starting harnx
    ///
    /// Exits 0 when nothing is wrong (warnings allowed unless --strict), 1
    /// when errors were found, and 2 when the check couldn't run.
    Validate(ValidateArgs),
}

/// Compact session logs to reduce history size.
///
/// Blocks until compaction finishes and streams progress. A "nothing to compact"
/// result is normal and reported as success (exit 0).
#[derive(Args, Debug, PartialEq, Eq)]
pub struct CompactArgs {
    #[command(subcommand)]
    pub command: CompactCommands,
}

#[derive(Subcommand, Debug, PartialEq, Eq)]
pub enum CompactCommands {
    /// Compact a specific session's log.
    ///
    /// Submits a compaction request, blocks until finished, and streams progress
    /// events until completion. If compaction is already in progress, attaches to
    /// the existing operation.
    ///
    /// Exits 0 on success (including when there is nothing to compact), and nonzero
    /// on failure.
    Session(CompactSessionArgs),
}

/// Compact a specific session.
///
/// Submits a compaction request, blocks until finished, and streams progress
/// events until completion. If compaction is already in progress, attaches to
/// the existing operation.
///
/// Exits 0 on success (including when there is nothing to compact), and nonzero
/// on failure.
#[derive(Args, Debug, PartialEq, Eq)]
pub struct CompactSessionArgs {
    /// Agent that owns the session (e.g., "agent-name" or "agent-name@cluster")
    pub agent: String,
    /// Session ID to compact
    pub session: String,
    /// Timeout in seconds to wait for compaction completion (0 = no timeout)
    #[arg(long, default_value = "60")]
    pub timeout: u64,
}

#[derive(Args, Debug, PartialEq, Eq)]
pub struct PromptArgs {
    /// Input text
    #[arg(trailing_var_arg = true)]
    text: Vec<String>,
}

#[derive(Args, Debug, PartialEq, Eq)]
pub struct ListArgs {
    #[command(subcommand)]
    pub command: ListSubcommands,
}

#[derive(Subcommand, Debug, PartialEq, Eq)]
pub enum ListSubcommands {
    /// List sessions (local or remote based on --agent context)
    Sessions,
    /// List remote NATS session streams that have no session metadata, and
    /// cohort session logs that no session record names (dry run, deletes
    /// nothing)
    OrphanStreams(ListOrphanStreamsArgs),
    /// List available tools, optionally matching a tool selector
    Tools(ListToolsArgs),
}

#[derive(Args, Debug, PartialEq, Eq)]
pub struct ListOrphanStreamsArgs {
    /// Cluster key from nats_servers/<name>.yaml
    #[arg(long)]
    pub cluster: String,
}

#[derive(Args, Debug, PartialEq, Eq)]
pub struct ListToolsArgs {
    /// Tool or toolset selector (omit to list all available tools)
    pub pattern: Option<String>,
    /// Print complete tool declarations as JSON instead of human-readable text
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug, PartialEq, Eq)]
pub struct InfoToolArgs {
    /// Exact tool name
    pub name: String,
    /// Print complete metadata and parameter schema as JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug, PartialEq, Eq)]
pub struct CallArgs {
    #[command(subcommand)]
    pub command: CallSubcommands,
}

#[derive(Subcommand, Debug, PartialEq, Eq)]
pub enum CallSubcommands {
    /// Invoke a tool with a JSON object of arguments
    Tool(CallToolArgs),
    /// Run a BashKit script whose inner tool calls use explicit or inferred tool selection
    Bash(CallBashArgs),
}

#[derive(Args, Debug, PartialEq, Eq)]
pub struct CallToolArgs {
    /// Exact tool name
    pub name: String,
    /// JSON object of arguments, quoted as one shell argument
    #[arg(value_name = "ARGS_JSON")]
    pub args_json: String,
    /// Print the complete tool result as JSON
    #[arg(long)]
    pub json: bool,
}

/// `harnx call bash` (#2630): one operator script call.
///
/// Selection: `--tools`/`--tool`/`-t` are explicit selectors (additive for
/// named agents); without any of them the literal command names are inferred
/// from bounded static analysis. Agent, timeout and token options come from
/// the existing global flags.
#[derive(Args, Debug, PartialEq, Eq)]
pub struct CallBashArgs {
    /// BashKit script, quoted as one shell argument; hyphens stay script content
    #[arg(value_name = "SCRIPT", allow_hyphen_values = true)]
    pub script: String,
    /// Tool selectors for the script's inner calls; repeatable, comma-separated
    /// (commas inside braces are preserved). Empty disables inference; agentless
    /// runs use pure shell, while named agents retain configured tools.
    #[arg(
        long = "tools",
        value_name = "SELECTORS",
        action = clap::ArgAction::Append
    )]
    pub tools: Vec<String>,
    /// Print the complete tool result as JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug, PartialEq, Eq)]
pub struct DumpArgs {
    #[command(subcommand)]
    pub command: DumpSubcommands,
}

#[derive(Subcommand, Debug, PartialEq, Eq)]
pub enum DumpSubcommands {
    /// Dump session transcript entries
    Session(DumpSessionArgs),
    /// Dump an attachment
    Attachment {
        /// The cid: URL to dump
        #[arg(allow_hyphen_values = true)]
        url: String,
        /// Write output to a file instead of stdout (long flag only, -f is reserved)
        #[arg(long)]
        output: Option<PathBuf>,
    },
}

#[derive(Args, Debug, PartialEq, Eq)]
pub struct DumpSessionArgs {
    pub agent_name: String,
    pub session_id: String,
    /// Output format: text (human-readable), yaml (--- documents), json (JSONL)
    #[arg(long, default_value = "text")]
    pub format: SessionFormat,
    /// Follow live updates (stream mode)
    #[arg(long)]
    pub follow: bool,
    /// Replay the session through harnx's loop protection and report
    /// where it would have warned, refused a call, or ended the turn, and
    /// which replies the output guard would have stopped
    #[arg(long, conflicts_with = "follow")]
    pub check_loop_detection: bool,
    /// Show history before a compaction sequence or "N back" (e.g. "1 back").
    /// Text only; each marker prints a command to open its earlier history.
    #[arg(long, value_name = "SEQ|N back", conflicts_with_all = ["follow", "check_loop_detection"])]
    pub before_compaction: Option<CompactionSelector>,
}

impl DumpSessionArgs {
    pub fn validate(&self) -> Result<()> {
        anyhow::ensure!(
            self.before_compaction.is_none() || self.format == SessionFormat::Text,
            "--before-compaction supports only --format text; JSON/YAML export the full log"
        );
        Ok(())
    }
}

#[derive(Args, Debug, PartialEq, Eq)]
pub struct OpenArgs {
    #[command(subcommand)]
    pub command: OpenSubcommands,
}

#[derive(Subcommand, Debug, PartialEq, Eq)]
pub enum OpenSubcommands {
    /// Open an attachment in the system application
    Attachment {
        /// The cid: URL to open
        #[arg(allow_hyphen_values = true)]
        url: String,
    },
}

#[derive(Args, Debug, PartialEq, Eq)]
pub struct InfoArgs {
    #[command(subcommand)]
    pub command: InfoSubcommands,
}

#[derive(Subcommand, Debug, PartialEq, Eq)]
pub enum InfoSubcommands {
    /// Inspect a tool's complete metadata and parameter schema
    Tool(InfoToolArgs),
    /// Print fully-rendered agent markdown
    Agent { name: String },
    /// Print saved session metadata (no transcript)
    Session {
        agent_name: String,
        session_id: String,
        /// Output format: text (human-readable), yaml, json
        #[arg(long, default_value = "text")]
        format: SessionFormat,
    },
    /// Report broker-side session storage statistics (read-only)
    Sessions(InfoSessionsArgs),
    /// Report how agents use the script-mode `bash` tool (read-only)
    ScriptUsage(InfoScriptUsageArgs),
}

/// `harnx info sessions` scope selection. The cluster is always explicit; a
/// single session id additionally requires `--agent`.
#[derive(Args, Debug, PartialEq, Eq)]
pub struct InfoSessionsArgs {
    /// Cluster key from nats_servers/<name>.yaml
    #[arg(long)]
    pub cluster: String,
    /// Restrict the report to one named agent (exact match; inline sessions never match)
    #[arg(long)]
    pub agent: Option<String>,
    /// One session's storage detail; requires --agent
    #[arg(requires = "agent")]
    pub session_id: Option<String>,
    /// Emit the typed JSON report instead of text
    #[arg(long)]
    pub json: bool,
}

impl Cli {
    /// The prompt text from the arguments, or else from a non-terminal stdin.
    pub fn text(&self) -> Result<Option<String>> {
        self.text_or_else(stdin_prompt::read_non_terminal_stdin)
    }

    /// Prompt arguments win and leave stdin unread: a caller that passes the
    /// prompt as arguments often leaves stdin an open pipe that never reaches
    /// EOF (agent shell tools, CI steps, `ssh host harnx ...`).
    fn text_or_else(&self, read_stdin: impl FnOnce() -> Result<String>) -> Result<Option<String>> {
        let text_args = match &self.command {
            Some(Commands::Prompt(args)) => &args.text,
            _ => &self.text,
        };
        if !text_args.is_empty() {
            return Ok(Some(text_args.join(" ")));
        }
        let stdin_text = read_stdin()?;
        let trimmed = stdin_text.trim();
        Ok((!trimmed.is_empty()).then(|| trimmed.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_info_agent(cli: Cli, expected: &str) {
        match cli.command {
            Some(Commands::Info(args)) => match args.command {
                InfoSubcommands::Agent { name } => {
                    assert_eq!(name, expected);
                }
                _ => panic!("unexpected info subcommand"),
            },
            other => panic!("unexpected command: {other:?}"),
        }
    }

    fn assert_info_session(
        cli: Cli,
        expected_agent: &str,
        expected_session: &str,
        expected_format: SessionFormat,
    ) {
        match cli.command {
            Some(Commands::Info(args)) => match args.command {
                InfoSubcommands::Session {
                    agent_name,
                    session_id,
                    format,
                } => {
                    assert_eq!(agent_name, expected_agent);
                    assert_eq!(session_id, expected_session);
                    assert_eq!(format, expected_format);
                }
                _ => panic!("unexpected info subcommand"),
            },
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn parses_info_agent() {
        let cli = Cli::try_parse_from(["harnx", "info", "agent", "example-agent"]).unwrap();
        assert_info_agent(cli, "example-agent");
    }

    #[test]
    fn parses_info_session_default_format() {
        let cli =
            Cli::try_parse_from(["harnx", "info", "session", "my-agent", "sess-123"]).unwrap();
        assert_info_session(cli, "my-agent", "sess-123", SessionFormat::Text);
    }

    #[test]
    fn parses_info_session_yaml_format() {
        let cli = Cli::try_parse_from([
            "harnx", "info", "session", "my-agent", "sess-123", "--format", "yaml",
        ])
        .unwrap();
        assert_info_session(cli, "my-agent", "sess-123", SessionFormat::Yaml);
    }

    #[test]
    fn parses_dump_session_with_format_and_follow() {
        let cli = Cli::try_parse_from([
            "harnx", "dump", "session", "a", "id", "--format", "json", "--follow",
        ])
        .unwrap();
        match cli.command {
            Some(Commands::Dump(args)) => match args.command {
                DumpSubcommands::Session(args) => {
                    assert_eq!(
                        (args.agent_name.as_str(), args.session_id.as_str()),
                        ("a", "id")
                    );
                    assert_eq!(args.format, SessionFormat::Json);
                    assert_eq!(
                        (
                            args.follow,
                            args.check_loop_detection,
                            args.before_compaction
                        ),
                        (true, false, None)
                    );
                }
                other => panic!("unexpected dump subcommand: {other:?}"),
            },
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn parses_dump_session_check_loop_detection() {
        let cli = Cli::try_parse_from([
            "harnx",
            "dump",
            "session",
            "a",
            "id",
            "--check-loop-detection",
        ])
        .unwrap();
        let Some(Commands::Dump(args)) = cli.command else {
            panic!("expected dump")
        };
        let DumpSubcommands::Session(args) = args.command else {
            panic!("expected dump session")
        };
        assert!(args.check_loop_detection);
        assert!(Cli::try_parse_from([
            "harnx",
            "dump",
            "session",
            "a",
            "id",
            "--check-loop-detection",
            "--follow",
        ])
        .is_err());
    }

    #[test]
    fn parses_dump_attachment_with_output_and_dash_session_id() {
        let url = concat!(
            "cid:media:pantheon%2Fatlas/-abcDE/",
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
        );
        let cli = Cli::try_parse_from([
            "harnx",
            "dump",
            "attachment",
            url,
            "--output",
            "attachment.txt",
        ])
        .unwrap();

        assert_eq!(
            cli.command,
            Some(Commands::Dump(DumpArgs {
                command: DumpSubcommands::Attachment {
                    url: url.to_string(),
                    output: Some(PathBuf::from("attachment.txt")),
                },
            }))
        );
    }

    #[test]
    fn parses_open_attachment_with_dash_session_id() {
        let url = concat!(
            "cid:media:_temp/-abcDE/",
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
        );
        let cli = Cli::try_parse_from(["harnx", "open", "attachment", url]).unwrap();

        assert_eq!(
            cli.command,
            Some(Commands::Open(OpenArgs {
                command: OpenSubcommands::Attachment {
                    url: url.to_string(),
                },
            }))
        );
    }

    #[test]
    fn delete_normalizes_agent_and_rejects_conflicting_cluster() {
        let mut args = DeleteSessionArgs {
            agent: "reviewer@prod".into(),
            session_id: "review-12345".into(),
            cluster: "prod".into(),
        };
        assert_eq!(args.agent_name().unwrap(), "reviewer");
        args.cluster = "local".into();
        assert!(args.agent_name().is_err());
        args.agent = "reviewer".into();
        assert_eq!(args.agent_name().unwrap(), "reviewer");
    }

    #[test]
    fn parses_delete_session() {
        let cli = Cli::try_parse_from([
            "harnx",
            "delete",
            "session",
            "sess-1",
            "--agent",
            "oracle",
            "--cluster",
            "local",
        ])
        .unwrap();
        assert_eq!(
            cli.command,
            Some(Commands::Delete(DeleteArgs {
                command: DeleteSubcommands::Session(DeleteSessionArgs {
                    agent: "oracle".into(),
                    session_id: "sess-1".into(),
                    cluster: "local".into(),
                }),
            }))
        );
    }

    #[test]
    fn parses_delete_orphan_streams() {
        let cli = Cli::try_parse_from([
            "harnx",
            "delete",
            "orphan-streams",
            "--cluster",
            "local",
            "--grace-hours",
            "48",
            "--max",
            "2",
        ])
        .unwrap();
        assert_eq!(
            cli.command,
            Some(Commands::Delete(DeleteArgs {
                command: DeleteSubcommands::OrphanStreams(DeleteOrphanStreamsArgs {
                    cluster: "local".into(),
                    grace_hours: Some(48),
                    max: 2,
                }),
            }))
        );
    }

    #[test]
    fn delete_orphan_streams_defaults_to_bounded_batch() {
        let cli = Cli::try_parse_from(["harnx", "delete", "orphan-streams", "--cluster", "local"])
            .unwrap();
        let Some(Commands::Delete(DeleteArgs {
            command: DeleteSubcommands::OrphanStreams(delete),
        })) = cli.command
        else {
            panic!("expected delete orphan-streams");
        };
        assert_eq!(delete.grace_hours, None);
        assert_eq!(
            delete.max,
            harnx_runtime::session_stream_gc::DEFAULT_MAX_ORPHAN_DELETIONS_PER_RUN
        );
    }

    #[test]
    fn parses_list_sessions() {
        let cli = Cli::try_parse_from(["harnx", "list", "sessions"]).unwrap();
        match cli.command {
            Some(Commands::List(args)) => {
                assert_eq!(args.command, ListSubcommands::Sessions);
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn parses_list_orphan_streams() {
        let cli =
            Cli::try_parse_from(["harnx", "list", "orphan-streams", "--cluster", "prod"]).unwrap();
        assert_eq!(
            cli.command,
            Some(Commands::List(ListArgs {
                command: ListSubcommands::OrphanStreams(ListOrphanStreamsArgs {
                    cluster: "prod".into()
                }),
            }))
        );
    }

    #[test]
    fn parses_info_sessions_cluster_scope() {
        let cli = Cli::try_parse_from(["harnx", "info", "sessions", "--cluster", "prod"]).unwrap();
        match cli.command {
            Some(Commands::Info(InfoArgs {
                command: InfoSubcommands::Sessions(args),
            })) => {
                assert_eq!(args.cluster, "prod");
                assert_eq!(args.agent, None);
                assert_eq!(args.session_id, None);
                assert!(!args.json);
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn parses_info_sessions_agent_scope() {
        let cli = Cli::try_parse_from([
            "harnx",
            "info",
            "sessions",
            "--cluster",
            "prod",
            "--agent",
            "plain",
        ])
        .unwrap();
        match cli.command {
            Some(Commands::Info(InfoArgs {
                command: InfoSubcommands::Sessions(args),
            })) => {
                assert_eq!(args.agent.as_deref(), Some("plain"));
                assert_eq!(args.session_id, None);
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn parses_info_sessions_single_session_scope_with_json() {
        let cli = Cli::try_parse_from([
            "harnx",
            "info",
            "sessions",
            "--cluster",
            "prod",
            "--agent",
            "plain",
            "sess-1",
            "--json",
        ])
        .unwrap();
        match cli.command {
            Some(Commands::Info(InfoArgs {
                command: InfoSubcommands::Sessions(args),
            })) => {
                assert_eq!(args.session_id.as_deref(), Some("sess-1"));
                assert!(args.json);
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn rejects_info_sessions_session_id_without_agent() {
        let result =
            Cli::try_parse_from(["harnx", "info", "sessions", "--cluster", "prod", "sess-1"]);
        assert!(
            result.is_err(),
            "a session id must require --agent at the parser layer"
        );
    }

    fn parse_script_usage(extra: &[&str]) -> Result<InfoScriptUsageArgs, clap::Error> {
        let mut argv = vec!["harnx", "info", "script-usage", "--cluster", "prod"];
        argv.extend_from_slice(extra);
        Cli::try_parse_from(argv).map(|cli| match cli.command {
            Some(Commands::Info(InfoArgs {
                command: InfoSubcommands::ScriptUsage(args),
            })) => args,
            other => panic!("unexpected command: {other:?}"),
        })
    }

    #[test]
    fn parses_info_script_usage_cluster_scope() {
        let args = parse_script_usage(&[]).unwrap();
        assert_eq!(args.cluster, "prod");
        assert_eq!(args.agent, None);
        assert_eq!(args.session_id, None);
        assert_eq!(args.since, None);
        assert!(!args.json);
    }

    #[test]
    fn parses_info_script_usage_agent_pattern_with_window() {
        let args = parse_script_usage(&[
            "--agent",
            "pantheon/*",
            "--since",
            "7d",
            "--until",
            "2026-11-20",
            "--json",
        ])
        .unwrap();
        assert_eq!(args.agent.as_deref(), Some("pantheon/*"));
        assert_eq!(args.since.as_deref(), Some("7d"));
        assert_eq!(args.until.as_deref(), Some("2026-11-20"));
        assert!(args.json);
    }

    #[test]
    fn parses_info_script_usage_session_view() {
        let args = parse_script_usage(&["--agent", "plain", "sess-1"]).unwrap();
        assert_eq!(args.session_id.as_deref(), Some("sess-1"));
    }

    #[test]
    fn rejects_info_script_usage_window_with_session_id() {
        assert!(parse_script_usage(&["--agent", "plain", "sess-1", "--since", "7d"]).is_err());
        assert!(parse_script_usage(&["--agent", "plain", "sess-1", "--until", "7d"]).is_err());
    }

    #[test]
    fn rejects_info_script_usage_session_id_without_agent() {
        assert!(parse_script_usage(&["sess-1"]).is_err());
    }

    #[test]
    fn parses_delete_expired_sessions_defaults() {
        let cli = Cli::try_parse_from(["harnx", "delete", "expired-sessions", "--cluster", "prod"])
            .unwrap();
        match cli.command {
            Some(Commands::Delete(DeleteArgs {
                command: DeleteSubcommands::ExpiredSessions(args),
            })) => {
                assert_eq!(args.cluster, "prod");
                assert_eq!(args.days, None);
                assert_eq!(args.agent, None);
                assert_eq!(
                    args.max,
                    harnx_runtime::manual_session_cleanup::DEFAULT_MANUAL_CLEANUP_MAX
                );
                assert!(!args.dry_run);
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn parses_delete_expired_sessions_overrides() {
        let cli = Cli::try_parse_from([
            "harnx",
            "delete",
            "expired-sessions",
            "--cluster",
            "prod",
            "--days",
            "7",
            "--agent",
            "plain",
            "--max",
            "2",
            "--dry-run",
        ])
        .unwrap();
        match cli.command {
            Some(Commands::Delete(DeleteArgs {
                command: DeleteSubcommands::ExpiredSessions(args),
            })) => {
                assert_eq!(args.days, Some(7));
                assert_eq!(args.agent.as_deref(), Some("plain"));
                assert_eq!(args.max, 2);
                assert!(args.dry_run);
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn rejects_old_session_delete_syntax() {
        // Old syntax: harnx session delete <id> --cluster <cluster>
        let result =
            Cli::try_parse_from(["harnx", "session", "delete", "sess-1", "--cluster", "local"]);
        assert!(
            result.is_err(),
            "Old session delete syntax should be rejected"
        );
    }

    #[test]
    fn rejects_old_list_sessions_flag() {
        // Old syntax: harnx --list-sessions
        let result = Cli::try_parse_from(["harnx", "--list-sessions"]);
        assert!(
            result.is_err(),
            "Old --list-sessions flag should be rejected"
        );
    }

    #[test]
    fn rejects_format_with_short_f() {
        // `-f` should parse as --file, not --format
        let result = Cli::try_parse_from(["harnx", "dump", "session", "a", "id", "-f", "json"]);
        // Should either error or parse `json` as a file, not as format
        if let Ok(cli) = result {
            if let Some(Commands::Dump(args)) = cli.command {
                if let DumpSubcommands::Session(args) = args.command {
                    // If it parses, -f was interpreted as --file, not --format
                    assert_eq!(args.format, SessionFormat::Text);
                    assert!(cli.file.contains(&"json".to_string()));
                }
            }
        }
        // Either it errors, or -f is treated as file (not format)
    }

    #[test]
    fn unrecognized_words_are_not_implicit_prompt_text() {
        assert!(Cli::try_parse_from(["harnx", "worker", "--cluster", "prod"]).is_err());
        assert!(Cli::try_parse_from(["harnx", "hello"]).is_err());
    }

    #[test]
    fn parses_prompt_subcommand_with_options_before_or_after_it() {
        let before = Cli::try_parse_from(["harnx", "--agent", "foo", "prompt", "hello"]).unwrap();
        let after = Cli::try_parse_from(["harnx", "prompt", "--agent", "foo", "hello"]).unwrap();

        for cli in [before, after] {
            assert_eq!(cli.agent.as_deref(), Some("foo"));
            assert_eq!(
                cli.command,
                Some(Commands::Prompt(super::PromptArgs {
                    text: vec!["hello".to_string()],
                }))
            );
        }
    }

    #[test]
    fn session_commands_require_an_explicit_agent() {
        assert!(
            Cli::try_parse_from(["harnx", "--session", "review-12345", "prompt", "hello"]).is_err()
        );
        assert!(Cli::try_parse_from([
            "harnx",
            "delete",
            "session",
            "review-12345",
            "--cluster",
            "local"
        ])
        .is_err());
        assert!(Cli::try_parse_from(["harnx", "info", "session", "review-12345"]).is_err());
        assert!(Cli::try_parse_from(["harnx", "dump", "session", "review-12345"]).is_err());
    }

    #[test]
    fn parses_prompt_invocation_limits_before_or_after_subcommand() {
        let before = Cli::try_parse_from([
            "harnx",
            "--timeout-secs",
            "12",
            "--token-budget",
            "345",
            "prompt",
            "hello",
        ])
        .unwrap();
        let after = Cli::try_parse_from([
            "harnx",
            "prompt",
            "--timeout-secs",
            "12",
            "--token-budget",
            "345",
            "hello",
        ])
        .unwrap();

        for cli in [before, after] {
            assert_eq!(cli.timeout_secs, Some(12));
            assert_eq!(cli.token_budget, Some(345));
        }
    }

    #[test]
    fn prompt_help_exposes_invocation_limits() {
        use clap::CommandFactory;
        let mut command = Cli::command();
        command.build();
        let help = command
            .find_subcommand_mut("prompt")
            .expect("prompt subcommand")
            .render_long_help()
            .to_string();

        assert!(help.contains("--timeout-secs <SECONDS>"));
        assert!(help.contains("0 or unset means no limit"));
        assert!(help.contains("--token-budget <TOKENS>"));
        assert!(help.contains("0 or unset means unlimited"));
    }

    #[test]
    fn parses_explicit_separator_prompt() {
        let cli = Cli::try_parse_from(["harnx", "--agent", "foo", "--", "info"]).unwrap();

        assert!(cli.command.is_none());
        assert_eq!(cli.agent.as_deref(), Some("foo"));
        assert_eq!(cli.text, vec!["info"]);
    }

    #[test]
    fn prompt_subcommand_accepts_option_like_text_after_separator() {
        let cli = Cli::try_parse_from(["harnx", "prompt", "--", "review", "--staged"]).unwrap();

        assert_eq!(
            cli.command,
            Some(Commands::Prompt(super::PromptArgs {
                text: vec!["review".to_string(), "--staged".to_string()],
            }))
        );
    }
}

#[cfg(test)]
mod agent_ref_tests {
    use super::Cli;
    use clap::Parser;
    use harnx_core::agent_ref::AgentRef;

    #[test]
    fn cli_agent_flag_preserves_local_agent_refs() {
        let cli = Cli::try_parse_from(["harnx", "--agent", "pkg/bar"]).unwrap();
        assert_eq!(
            AgentRef::parse(cli.agent.as_deref().unwrap()),
            AgentRef::Local("pkg/bar".into())
        );
    }

    #[test]
    fn cli_agent_flag_preserves_remote_agent_refs() {
        let cli = Cli::try_parse_from(["harnx", "--agent", "bar@foo"]).unwrap();
        assert_eq!(
            AgentRef::parse(cli.agent.as_deref().unwrap()),
            AgentRef::Remote {
                agent: "bar".into(),
                cluster: "foo".into(),
            }
        );
    }
}

#[cfg(test)]
mod compact_command_tests {
    use super::*;
    use clap::Parser;

    fn assert_compact_command(cli: Cli, expected: CompactSessionArgs) {
        assert_eq!(
            cli.command,
            Some(Commands::Compact(CompactArgs {
                command: CompactCommands::Session(expected),
            }))
        );
    }

    #[test]
    fn parses_compact_session_command() {
        let cli = Cli::try_parse_from(["harnx", "compact", "session", "my-agent", "session-123"])
            .unwrap();
        assert_compact_command(
            cli,
            CompactSessionArgs {
                agent: "my-agent".into(),
                session: "session-123".into(),
                timeout: 60,
            },
        );
    }

    #[test]
    fn parses_compact_session_with_timeout() {
        let cli = Cli::try_parse_from([
            "harnx",
            "compact",
            "session",
            "--timeout",
            "120",
            "my-agent@cluster",
            "session-456",
        ])
        .unwrap();
        assert_compact_command(
            cli,
            CompactSessionArgs {
                agent: "my-agent@cluster".into(),
                session: "session-456".into(),
                timeout: 120,
            },
        );
    }

    #[test]
    fn compact_session_shows_help_for_missing_args() {
        let result = Cli::try_parse_from(["harnx", "compact", "session"]);
        assert!(result.is_err(), "should require agent and session args");
    }

    #[test]
    fn compact_help_works() {
        use clap::CommandFactory;
        let mut cmd = Cli::command();
        cmd.build();
        let compact_cmd = cmd
            .find_subcommand_mut("compact")
            .expect("compact subcommand");
        let help = compact_cmd.render_long_help().to_string();
        assert!(help.contains("Compact session logs"));
        assert!(help.contains("session"));
    }
}

#[cfg(test)]
#[path = "cli/interact_command_tests.rs"]
mod interact_command_tests;

#[cfg(test)]
#[path = "cli/surface_command_tests.rs"]
mod surface_command_tests;

#[cfg(test)]
#[path = "cli/stdin_prompt_tests.rs"]
mod stdin_prompt_tests;

#[cfg(test)]
#[path = "cli/tool_tests.rs"]
mod tool_tests;

#[cfg(test)]
mod dump_tests;
