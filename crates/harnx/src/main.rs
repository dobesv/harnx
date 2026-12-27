mod agent_event_sink;
mod broker_notice_stderr;
mod cli;
mod cli_event_sink;
mod cli_replay_sink;
mod compact;
mod credentials_cmd;
mod expired_sessions_cmd;
mod interact;
mod main_runtime;
mod oneshot_nats;
mod orphan_streams_cmd;
mod response_inputs;
mod script_usage_cmd;
mod script_usage_failures;
mod script_usage_figures;
mod script_usage_render;
mod session_attach;
mod session_dump;
mod session_stats_cmd;
mod session_stats_render;
mod stderr_guard;
mod streaming_think_segmenter;
mod surface;
mod tool_cmd;
mod validate_cmd;

/// Heap-usage guard installed as the process allocator: aborts with a backtrace
/// if live heap exceeds `HARNX_HEAP_LIMIT_MB`. Disarmed (plain passthrough to
/// the underlying allocator) when that env var is unset. Diagnostic for the #842
/// runaway-allocation OOM. The underlying allocator is the script VM's memory
/// meter, which `python3` needs as the process's global allocator
/// (`harnx_script::VmAllocator`).
#[global_allocator]
static GLOBAL_ALLOC: harnx_core::alloc_guard::HeapGuard<harnx_script::VmAllocator> =
    harnx_core::alloc_guard::HeapGuard::wrapping(harnx_script::VM_ALLOCATOR);

#[cfg(test)]
pub mod test_utils;

pub use harnx_core::safety as mcp_safety;
pub use harnx_runtime::{client, commands, config, tool};
pub use harnx_tui as tui;

use crate::cli::{
    Cli, Commands, DeleteSessionArgs, DeleteSubcommands, DumpSubcommands, InfoSubcommands,
    ListSubcommands, OpenSubcommands,
};
use crate::client::{list_models, ModelType};
use crate::config::{
    list_agents, load_env_file, macro_execute, render_agent_dump, Config, GlobalConfig, Input,
    WorkingMode,
};
use crate::main_runtime::CommandInterrupt;
use crate::tui::{TranscriptItem, Tui};
use harnx_core::agent_config::collect_agent_variables;
use harnx_core::event::{AgentEventSink, AgentSource};
use harnx_render::{render_error, MarkdownRender};
use harnx_runtime::config::SessionMeta;
use harnx_runtime::nats_admin::{CanonicalMetadataPurge, SessionDeleteResult};
use harnx_runtime::utils::*;
use harnx_tui::types::InitialPrompt;

use anyhow::{bail, Context, Result};
use clap::Parser;
use harnx_runtime::config::ConfigLock;
use harnx_runtime::nats_local_server::LocalBrokerScope;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

fn invocation_limit_reached(error: &anyhow::Error) -> bool {
    error.is::<oneshot_nats::InvocationLimitReached>()
}

/// A one-shot turn's result is already classified at its source: the Ctrl+C
/// arm names itself `"interrupted by user"`, a failed timeout append carries
/// its own "not safe to retry" message, and an invocation limit is marked so
/// it still wins downstream. So every `Err` passes through untouched here —
/// only a successful result gets normalized, into the generic interrupted
/// message, when the abort signal was set somewhere along the way.
fn classify_one_shot_exit<T>(result: anyhow::Result<T>, aborted: bool) -> anyhow::Result<T> {
    let value = result?;
    if aborted {
        bail!("interrupted by user");
    }
    Ok(value)
}

/// Routing decision for `list sessions` handler.
/// Extracted as a pure function for testability.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ListSessionsTarget {
    /// List sessions from the shared local NATS cluster.
    Local,
    /// List sessions from a remote NATS cluster.
    Remote { cluster: String },
}

/// Pure routing decision for `list sessions`.
/// Given the remote agent context, returns whether to list local or remote sessions.
///
/// This function encapsulates the branch selection logic so it can be unit-tested
/// without requiring a live NATS cluster or mocking async I/O.
fn resolve_list_sessions_target(config: &Config) -> ListSessionsTarget {
    match config.remote_agent.as_ref() {
        Some((_, cluster)) => ListSessionsTarget::Remote {
            cluster: cluster.clone(),
        },
        None if config.default_cluster_key() == harnx_runtime::config::LOCAL_CLUSTER_KEY => {
            ListSessionsTarget::Local
        }
        None => ListSessionsTarget::Remote {
            cluster: config.default_cluster_key().to_string(),
        },
    }
}

/// Format session metadata as an owner and readable ID per line.
/// This helper is extracted for testability without touching stdout.
fn format_sessions_for_output(sessions: &[SessionMeta]) -> String {
    let ids: Vec<String> = sessions
        .iter()
        .map(|s| {
            format!(
                "{}\t{}",
                s.agent_name.as_deref().unwrap_or("<inline>"),
                s.id
            )
        })
        .collect();
    ids.join("\n")
}

/// Format session metadata as a JSON array for scripts.
fn format_sessions_as_json(sessions: &[SessionMeta]) -> Result<String> {
    let sessions: Vec<_> = sessions
        .iter()
        .map(|session| {
            let updated_at = session.modified.map(|modified| {
                chrono::DateTime::<chrono::Utc>::from(modified)
                    .to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true)
            });
            serde_json::json!({
                "agent": session.agent_name,
                "session_id": session.id,
                "title": session.title,
                "updated_at": updated_at,
                "parent_session_id": session.parent_session_id,
                "directory": session.directory(),
            })
        })
        .collect();
    Ok(serde_json::to_string_pretty(&sessions)?)
}

/// Outcome of a remote list-sessions operation.
/// This pure helper enables unit-testing the error-propagation path without
/// mocking the async NATS client or relying on assertion side-effects.
#[derive(Debug, PartialEq, Eq)]
enum ListSessionsOutcome {
    /// Sessions fetched successfully; output to be printed to stdout.
    Print(String),
    /// Remote fetch failed; error message for stderr and non-zero exit.
    Error(String),
}

/// Map a remote list-sessions result to an outcome for the CLI.
/// Ok(sessions) → Print(formatted output)
/// Err(e) → Error(error message)
///
/// This helper exists to make error-propagation genuinely testable.
/// The handler calls this and then performs the actual println/eprintln/return-Err.
fn remote_list_outcome(
    result: Result<Vec<SessionMeta>, anyhow::Error>,
    json: bool,
) -> ListSessionsOutcome {
    let output = result.and_then(|sessions| {
        if json {
            format_sessions_as_json(&sessions)
        } else {
            Ok(format_sessions_for_output(&sessions))
        }
    });
    match output {
        Ok(output) => ListSessionsOutcome::Print(output),
        Err(e) => ListSessionsOutcome::Error(format!("{e:#}")),
    }
}

fn main() -> Result<std::process::ExitCode> {
    main_runtime::run(|| Box::pin(async_main()))
}

async fn async_main() -> Result<std::process::ExitCode> {
    load_env_file()?;
    let cli = Cli::parse();
    setup_logger(LogSink::File)?;
    let telemetry = harnx_telemetry::init_telemetry("harnx")?;
    harnx_core::alloc_guard::init_from_env();

    let result = run_main(cli).await;
    telemetry.shutdown().await;
    let (error, exit_code) = result?;
    if let Some(error) = error {
        if invocation_limit_reached(&error) {
            return Ok(std::process::ExitCode::from(
                oneshot_nats::INVOCATION_LIMIT_EXIT_CODE as u8,
            ));
        }
        render_error(error);
        return Ok(std::process::ExitCode::FAILURE);
    }
    // Returning drops the Tokio runtime and its broker supervision tasks.
    // process::exit bypasses that cleanup, leaving a broker bound on platforms
    // without Linux's parent-death signal and preventing immediate restart.
    Ok(std::process::ExitCode::from(exit_code))
}

async fn init_frontend_config(working_mode: WorkingMode, info_flag: bool) -> Result<Config> {
    let mut config = Config::init(working_mode, info_flag).await?;
    config.apply_frontend_nats_routing();
    Ok(config)
}

async fn run_main(cli: Cli) -> Result<(Option<anyhow::Error>, u8)> {
    // Frontend execution scope (design 8/11): begins before any subcommand
    // dispatch or configuration, so every CLI/TUI path in this process shares
    // one patient managed-local acquisition, one notice route, and one
    // explicit shutdown. `LocalBrokerScope::begin` installs stderr as the
    // bootstrap notice route — independent of the CLI event sink, so
    // `--final-only` cannot suppress or redirect broker wait notices.
    let mut broker_scope = LocalBrokerScope::begin(broker_notice_stderr::sink())?;
    let result = dispatch_cli(cli).await;
    // Awaited shutdown on the normal, error, and cancel paths alike, after
    // the dispatched command has released its worker guards.
    if let Err(shutdown_error) = broker_scope.shutdown().await {
        log::warn!("shared local NATS shutdown did not finish cleanly: {shutdown_error:#}");
        if result.is_ok() {
            return Err(shutdown_error);
        }
    }
    result
}

async fn dispatch_cli(cli: Cli) -> Result<(Option<anyhow::Error>, u8)> {
    match &cli.command {
        Some(
            command @ (Commands::Info(_)
            | Commands::Dump(_)
            | Commands::Open(_)
            | Commands::Delete(_)
            | Commands::List(_)
            | Commands::Call(_)
            | Commands::Interact(_)
            | Commands::Surface(_)
            | Commands::Credentials(_)
            | Commands::Compact(_)
            | Commands::Validate(_)),
        ) => {
            let interrupt = CommandInterrupt::new();
            let exit_code = interrupt
                .run(run_command(command, &cli, &interrupt))
                .await?;
            return Ok((None, exit_code));
        }
        Some(Commands::Prompt(_)) | None => {}
    }
    run_prompt_or_tui(cli).await
}

fn prompt_working_mode(cli: &Cli, has_text: bool) -> WorkingMode {
    match &cli.command {
        Some(Commands::Prompt(args)) if args.tui => WorkingMode::Tui,
        Some(Commands::Prompt(_)) => WorkingMode::Cmd,
        _ if has_text || !cli.file.is_empty() => WorkingMode::Cmd,
        _ => WorkingMode::Tui,
    }
}

async fn run_prompt_or_tui(mut cli: Cli) -> Result<(Option<anyhow::Error>, u8)> {
    cli.prepare_tui_prompt()?;
    let text = cli.text()?;
    let working_mode = prompt_working_mode(&cli, text.is_some());
    let info_flag = legacy_info_flag(&cli);
    let config = Arc::new(ConfigLock::new(
        init_frontend_config(working_mode, info_flag).await?,
    ));
    Ok((run(config, cli, text).await.err(), 0))
}

async fn run_command(command: &Commands, cli: &Cli, interrupt: &CommandInterrupt) -> Result<u8> {
    match command {
        Commands::Prompt(_) => bail!("prompt commands use the one-shot execution path"),
        Commands::Call(args) => match &args.command {
            crate::cli::CallSubcommands::Tool(args) => {
                tool_cmd::run(
                    cli,
                    harnx_runtime::operator_tools::OperatorToolCommand::Call {
                        name: args.name.clone(),
                        args_json: args.args_json.clone(),
                        tool_input: None,
                    },
                    args.json,
                    interrupt,
                )
                .await
            }
            // Selection and script analysis happen before configuration or
            // worker startup, so bad scripts fail fast (#2630).
            crate::cli::CallSubcommands::Bash(args) => {
                let command = tool_cmd::call_bash_command(cli, args)?;
                tool_cmd::run(cli, command, args.json, interrupt).await
            }
        },
        Commands::Info(info_args) => run_info_command(info_args, cli, interrupt).await,
        Commands::Dump(dump_args) => run_dump_command(dump_args, interrupt).await.map(|()| 0),
        Commands::Open(open_args) => run_open_command(open_args).await.map(|()| 0),
        Commands::Delete(delete_args) => run_delete_command(delete_args, interrupt).await,
        Commands::List(list_args) => run_list_command(list_args, cli, interrupt).await,
        Commands::Interact(interact_args) => interact::run_interact_command(interact_args).await,
        Commands::Surface(surface_args) => surface::run_surface_command(surface_args).await,
        Commands::Credentials(credentials_args) => {
            credentials_cmd::run(cli, credentials_args, interrupt).await
        }
        Commands::Compact(compact_args) => {
            compact::run_compact_command(compact_args, interrupt).await
        }
        // Reads files only: never initializes Config or reaches a broker.
        Commands::Validate(validate_args) => Ok(validate_cmd::run(validate_args).await),
    }
}

async fn run_info_command(
    info_args: &crate::cli::InfoArgs,
    cli: &Cli,
    interrupt: &CommandInterrupt,
) -> Result<u8> {
    match &info_args.command {
        InfoSubcommands::Tool(args) => {
            tool_cmd::run(
                cli,
                harnx_runtime::operator_tools::OperatorToolCommand::Info {
                    name: args.name.clone(),
                },
                args.json,
                interrupt,
            )
            .await
        }
        InfoSubcommands::Agent { name } => {
            let config = init_frontend_config(WorkingMode::Cmd, true).await?;
            let out = render_agent_dump(&config, name)?;
            println!("{out}");
            Ok(0)
        }
        InfoSubcommands::Session {
            agent_name,
            session_id,
            format,
        } => run_info_session(agent_name, session_id, format)
            .await
            .map(|()| 0),
        InfoSubcommands::Sessions(args) => session_stats_cmd::run(args).await,
        InfoSubcommands::ScriptUsage(args) => script_usage_cmd::run(args).await,
    }
}

async fn run_info_session(
    agent_name: &str,
    session_id: &str,
    format: &harnx_runtime::config::SessionFormat,
) -> Result<()> {
    use harnx_runtime::config::SessionFormat;
    let config = init_frontend_config(WorkingMode::Cmd, true).await?;
    match format {
        SessionFormat::Text => {
            let (agent, cluster) = config.resolve_session_agent(agent_name)?;
            let session = harnx_runtime::config::load_session_for_render(
                &config,
                Some(&cluster),
                session_id,
                &agent,
            )
            .await?;
            let out = harnx_runtime::config::session::render(&session)?;
            println!("{out}");
        }
        SessionFormat::Yaml | SessionFormat::Json => {
            let metadata = fetch_session_metadata(&config, session_id, agent_name).await?;
            let out = match format {
                SessionFormat::Yaml => harnx_runtime::config::render_metadata_yaml(&metadata)?,
                SessionFormat::Json => harnx_runtime::config::render_metadata_json(&metadata)?,
                SessionFormat::Text => unreachable!(),
            };
            println!("{out}");
        }
    }
    Ok(())
}

async fn fetch_session_metadata(
    config: &Config,
    session_id: &str,
    agent_name: &str,
) -> Result<harnx_runtime::nats_session_metadata::SessionMetadata> {
    Ok(
        harnx_runtime::config::session_metadata_for_agent(config, agent_name, session_id)
            .await?
            .1,
    )
}

async fn run_dump_command(
    dump_args: &crate::cli::DumpArgs,
    interrupt: &CommandInterrupt,
) -> Result<()> {
    match &dump_args.command {
        DumpSubcommands::Session(args) => {
            args.validate()?;
            if args.check_loop_detection {
                return run_check_loop_detection(&args.session_id, &args.agent_name, &args.format)
                    .await;
            }
            if args.follow {
                return run_dump_session_follow(args, interrupt).await;
            }
            run_dump_session_once(args).await
        }
        DumpSubcommands::Attachment { url, output } => {
            run_dump_attachment(url, output.as_deref()).await
        }
    }
}

async fn run_open_command(open_args: &crate::cli::OpenArgs) -> Result<()> {
    match &open_args.command {
        OpenSubcommands::Attachment { url } => run_open_attachment(url).await,
    }
}

async fn resolve_attachment(url: &str) -> Result<harnx_blob_store::ResolvedBlob> {
    let url = harnx_core::cid_url::CidUrl::parse(url).context("parse cid: URL")?;
    let config = init_frontend_config(WorkingMode::Cmd, true).await?;
    let cluster = config.default_cluster_key().to_string();
    let jetstream = config.nats_jetstream(&cluster).await?;
    harnx_blob_store::resolve(&jetstream, &url).await
}

async fn run_dump_attachment(url: &str, output: Option<&std::path::Path>) -> Result<()> {
    use std::io::Write;

    let resolved = resolve_attachment(url).await?;
    if let Some(path) = output {
        tokio::fs::write(path, &resolved.bytes)
            .await
            .with_context(|| format!("write attachment to '{}'", path.display()))?;
        return Ok(());
    }
    if !is_text_mime(&resolved.mime_type) {
        bail!(
            "binary attachment ({}, {}) cannot be dumped to stdout; use 'harnx open attachment <url>' or '--output <path>'",
            resolved.mime_type,
            harnx_core::safety::format_size(resolved.bytes.len())
        );
    }
    std::io::stdout()
        .write_all(&resolved.bytes)
        .context("write attachment to stdout")?;
    std::io::stdout()
        .flush()
        .context("flush attachment output")?;
    Ok(())
}

async fn run_open_attachment(url: &str) -> Result<()> {
    let resolved = resolve_attachment(url).await?;
    let path = write_open_temp_file(&resolved.bytes, &resolved.mime_type)?;
    open::that_detached(&path)
        .with_context(|| format!("open attachment temp file '{}'", path.display()))?;
    Ok(())
}

fn write_open_temp_file(bytes: &[u8], mime_type: &str) -> Result<std::path::PathBuf> {
    use std::io::Write;

    let extension = extension_for_mime(mime_type);
    let suffix = format!(".{extension}");
    let mut file = tempfile::Builder::new()
        .prefix("harnx-attachment-")
        .suffix(&suffix)
        .tempfile()
        .context("create attachment temp file")?;
    file.write_all(bytes)
        .context("write attachment temp file")?;
    file.flush().context("flush attachment temp file")?;
    let (_, path) = file
        .keep()
        .map_err(|error| error.error)
        .context("persist attachment temp file")?;
    Ok(path)
}

fn extension_for_mime(mime_type: &str) -> &'static str {
    const PREFERRED: &[(&str, &str)] = &[
        ("text/plain", "txt"),
        ("text/markdown", "md"),
        ("text/html", "html"),
        ("text/csv", "csv"),
        ("application/json", "json"),
        ("application/xml", "xml"),
        ("application/yaml", "yaml"),
        ("application/x-yaml", "yaml"),
        ("application/toml", "toml"),
        ("image/jpeg", "jpg"),
    ];
    let mime_type = base_mime_type(mime_type).to_ascii_lowercase();
    if let Some((_, extension)) = PREFERRED.iter().find(|(mime, _)| *mime == mime_type) {
        return extension;
    }
    let extension = mime_guess::get_mime_extensions_str(&mime_type)
        .and_then(|extensions| extensions.first())
        .copied()
        .unwrap_or("bin");
    const UNSAFE_EXTENSIONS: &[&str] = &[
        "bat", "cmd", "com", "exe", "vbs", "vbe", "js", "jse", "wsf", "wsh", "scr", "ps1", "sh",
        "bash",
    ];
    if UNSAFE_EXTENSIONS.contains(&extension) {
        "bin"
    } else {
        extension
    }
}

fn is_text_mime(mime_type: &str) -> bool {
    let mime_type = base_mime_type(mime_type).to_ascii_lowercase();
    mime_type.starts_with("text/")
        || matches!(
            mime_type.as_str(),
            "application/json"
                | "application/javascript"
                | "application/xml"
                | "application/yaml"
                | "application/x-yaml"
                | "application/toml"
                | "application/sql"
                | "application/graphql"
        )
}

fn base_mime_type(mime_type: &str) -> &str {
    mime_type.split(';').next().unwrap_or_default().trim()
}

fn tool_decl_map(config: &Config) -> HashMap<String, harnx_core::tool::ToolDeclaration> {
    let active_pkg = config.active_package();
    let (declarations, _) =
        config.tool_declarations_for_use_tools(Some("*"), active_pkg.as_deref());
    declarations
        .into_iter()
        .map(|declaration| (declaration.name.clone(), declaration))
        .collect()
}

fn new_text_dump_sink() -> Arc<dyn AgentEventSink> {
    Arc::new(crate::cli_replay_sink::CliReplayEventSink::default())
}

/// Effective entries for structured exports and loop analysis. Text dumps use
/// the raw log so the shared view can resolve mutations and compaction ancestry.
async fn load_session_entries(
    config: &Config,
    agent_name: &str,
    session_id: &str,
) -> Result<Vec<(u64, harnx_core::session::SessionLogEntry)>> {
    let raw = load_raw_session_entries(config, agent_name, session_id).await?;
    harnx_core::session_reconstruct::apply_log_mutations_nats(&raw)
}

async fn load_raw_session_entries(
    config: &Config,
    agent_name: &str,
    session_id: &str,
) -> Result<Vec<(u64, harnx_core::session::SessionLogEntry)>> {
    let (jetstream, metadata) =
        harnx_runtime::config::session_metadata_for_agent(config, agent_name, session_id).await?;
    let log =
        harnx_runtime::nats_session_log::NatsSessionLog::new(jetstream, metadata.storage_key());
    log.load_events_async().await
}

async fn run_dump_session_once(args: &crate::cli::DumpSessionArgs) -> Result<()> {
    let config = init_frontend_config(WorkingMode::Cmd, true).await?;
    let entries = match args.format {
        harnx_runtime::config::SessionFormat::Text => {
            load_raw_session_entries(&config, &args.agent_name, &args.session_id).await?
        }
        _ => load_session_entries(&config, &args.agent_name, &args.session_id).await?,
    };
    let renderer =
        session_dump::DumpRenderer::new(args, tool_decl_map(&config), new_text_dump_sink());
    renderer.replay(&entries, 0)
}

async fn run_check_loop_detection(
    session_id: &str,
    agent_name: &str,
    format: &harnx_runtime::config::SessionFormat,
) -> Result<()> {
    use harnx_runtime::config::SessionFormat;
    anyhow::ensure!(
        !matches!(format, SessionFormat::Yaml),
        "--check-loop-detection supports --format text or --format json"
    );
    let config = init_frontend_config(WorkingMode::Cmd, true).await?;
    let entries = load_session_entries(&config, agent_name, session_id).await?;
    let report = harnx_core::loop_guard::replay::check_session(&entries);
    match format {
        SessionFormat::Json => println!("{}", serde_json::to_string(&report)?),
        _ => print!("{}", report.render_text()),
    }
    Ok(())
}

async fn run_dump_session_follow(
    args: &crate::cli::DumpSessionArgs,
    interrupt: &CommandInterrupt,
) -> Result<()> {
    use std::io::Write;

    let config = init_frontend_config(WorkingMode::Cmd, true).await?;
    let (_, cluster) = config.resolve_session_agent(&args.agent_name)?;
    let (jetstream, metadata) = harnx_runtime::config::session_metadata_for_agent(
        &config,
        &args.agent_name,
        &args.session_id,
    )
    .await?;
    let client = config.nats_client(&cluster).await?;
    let mut stream = harnx_runtime::nats_event_sink::SessionEventStream::attach(
        jetstream,
        client,
        &metadata.storage_key(),
    )
    .await?;
    let renderer =
        session_dump::DumpRenderer::new(args, tool_decl_map(&config), new_text_dump_sink());

    // Replay initial history
    let abort = interrupt.handle_in_command();
    renderer.replay(stream.history(), 0)?;
    std::io::stdout().flush()?;

    // Follow loop: durable-only, with periodic poll timeout for lossy advisories
    loop {
        tokio::select! {
            // Advisory wake-up (lossy)
            maybe_event = stream.next() => {
                if maybe_event.is_none() {
                    return Ok(()); // subscription closed
                }
            }
            // Periodic poll timeout — REQUIRED for entries with no advisory (e.g. TurnEnd)
            _ = tokio::time::sleep(tokio::time::Duration::from_millis(1000)) => {}
            // Clean exit on Ctrl-C
            _ = wait_abort_signal(abort) => {
                return Ok(());
            }
        }

        // On wake, check for new durable entries
        flush_new_entries(&mut stream, &args.format, &renderer).await?;
    }
}

/// Flush any new entries appended to the stream history since last refresh.
async fn flush_new_entries(
    stream: &mut harnx_runtime::nats_event_sink::SessionEventStream,
    format: &harnx_runtime::config::SessionFormat,
    renderer: &session_dump::DumpRenderer<'_>,
) -> Result<()> {
    use std::io::Write;

    let old_len = stream.history().len();
    let after_seq = stream.last_applied_seq();
    let refreshed = match stream.refresh_history().await {
        Ok(refreshed) => refreshed,
        Err(error) => {
            log::warn!("failed to refresh durable session dump: {error:#}");
            return Ok(());
        }
    };
    if !refreshed {
        return Ok(());
    }
    let entries = match format {
        harnx_runtime::config::SessionFormat::Text => stream.history(),
        _ => &stream.history()[old_len..],
    };
    renderer.replay(entries, after_seq)?;
    std::io::stdout().flush()?;
    Ok(())
}

async fn run_delete_command(
    delete_args: &crate::cli::DeleteArgs,
    interrupt: &CommandInterrupt,
) -> Result<u8> {
    match &delete_args.command {
        DeleteSubcommands::Session(args) => run_session_delete_command(args).await.map(|()| 0),
        DeleteSubcommands::OrphanStreams(args) => {
            orphan_streams_cmd::run_orphan_stream_delete_command(args, interrupt)
                .await
                .map(|()| 0)
        }
        // The expired-sessions pass maps its own exit status: a pass that ran
        // with per-session failures still prints its summary, then exits
        // nonzero via the returned code.
        DeleteSubcommands::ExpiredSessions(args) => expired_sessions_cmd::run(args).await,
    }
}

async fn run_list_command(
    list_args: &crate::cli::ListArgs,
    cli: &Cli,
    interrupt: &CommandInterrupt,
) -> Result<u8> {
    match &list_args.command {
        ListSubcommands::Sessions(args) => run_list_sessions(cli, args.json, interrupt)
            .await
            .map(|()| 0),
        ListSubcommands::OrphanStreams(args) => {
            orphan_streams_cmd::run_list_orphan_streams_command(args)
                .await
                .map(|()| 0)
        }
        ListSubcommands::Tools(args) => {
            tool_cmd::run(
                cli,
                harnx_runtime::operator_tools::OperatorToolCommand::List {
                    pattern: args.pattern.clone(),
                },
                args.json,
                interrupt,
            )
            .await
        }
    }
}

async fn run_list_sessions(cli: &Cli, json: bool, interrupt: &CommandInterrupt) -> Result<()> {
    let mut config = init_frontend_config(WorkingMode::Cmd, true).await?;

    // Activate remote agent if specified via --agent
    if let Some(agent_str) = &cli.agent {
        use harnx_core::agent_ref::AgentRef;
        if let AgentRef::Remote { agent, cluster } = AgentRef::parse(agent_str.as_str()) {
            config.set_remote_agent(agent.into_owned(), cluster.into_owned());
        }
    }

    let target = resolve_list_sessions_target(&config);
    let cluster_label = match &target {
        ListSessionsTarget::Remote { cluster } => format!(" for cluster '{cluster}'"),
        ListSessionsTarget::Local => String::new(),
    };
    // Ctrl-C cancels this listing's patient managed-local wait; the shared
    // acquisition itself is owned by the frontend scope and survives.
    let abort = interrupt.handle_in_command();
    let outcome = match target {
        ListSessionsTarget::Remote { cluster } => {
            let result = config
                .list_remote_sessions_with_abort(&cluster, Some(abort))
                .await;
            remote_list_outcome(result, json)
        }
        ListSessionsTarget::Local => {
            let cluster = config.default_cluster_key().to_string();
            let result = config
                .list_remote_sessions_with_abort(&cluster, Some(abort))
                .await;
            remote_list_outcome(result, json)
        }
    };
    match outcome {
        ListSessionsOutcome::Print(output) => {
            println!("{output}");
        }
        ListSessionsOutcome::Error(msg) => {
            eprintln!("error: could not list sessions{cluster_label}: {msg}");
            return Err(anyhow::anyhow!("{msg}"));
        }
    }
    Ok(())
}

async fn run_session_delete_command(delete_args: &DeleteSessionArgs) -> Result<()> {
    let config = init_frontend_config(WorkingMode::Cmd, true).await?;
    let agent = delete_args.agent_name()?;
    let result = harnx_runtime::nats_admin::delete_remote_session(
        &config,
        &delete_args.cluster,
        &agent,
        &delete_args.session_id,
    )
    .await?;

    println!(
        "{}",
        session_delete_report(&delete_args.session_id, &delete_args.cluster, &result)?
    );
    Ok(())
}

fn session_delete_report(
    session: &str,
    cluster: &str,
    result: &SessionDeleteResult,
) -> Result<String> {
    let revision_changed = result.canonical_metadata == CanonicalMetadataPurge::RevisionChanged;
    let (status, detail) = if revision_changed {
        (
            "Incomplete deletion of remote session",
            "canonical metadata purge skipped because its revision changed; ",
        )
    } else if result.removed_anything() {
        ("Deleted remote session", "")
    } else {
        return Ok(format!(
            "Remote session '{session}' on cluster '{cluster}' not found; nothing to delete."
        ));
    };
    let report = format!(
        "{status} '{session}' on cluster '{cluster}' ({detail}stream_deleted={}, \
         lease_deleted={}, metadata_keys_deleted={}, attachments_deleted={})",
        result.stream_deleted,
        result.lease_deleted,
        result.metadata_keys_deleted,
        result.attachments_deleted
    );
    anyhow::ensure!(!revision_changed, "{report}");
    Ok(report)
}

fn legacy_info_flag(cli: &Cli) -> bool {
    cli.info
        || cli.sync_models
        || cli.list_models
        || cli.list_agents
        || cli.list_assistant_agents
        || cli.list_rags
        || cli.list_macros
}

fn command_only_needs_supplied_session(cli: &Cli) -> bool {
    cli.info
}

async fn apply_session_arg(
    config: &GlobalConfig,
    cli: &Cli,
    abort_signal: &AbortSignal,
) -> Result<()> {
    let Some(session) = &cli.session else {
        return Ok(());
    };
    if session.is_none() && command_only_needs_supplied_session(cli) {
        return Ok(());
    }
    let session = match session {
        Some(s) => s.clone(),
        // Patient, caller-cancellable managed-local wait: the bootstrap abort
        // wakes this reservation, the broker scope owns the shared startup.
        None => Config::reserve_new_session_id_with_abort(config, Some(abort_signal)).await?,
    };
    config.write().use_session(Some(&session))
}

async fn activate_cli_agent(
    config: &GlobalConfig,
    cli: &Cli,
    agent: &str,
    abort_signal: &AbortSignal,
) -> Result<()> {
    config.write().agent_variables = collect_agent_variables(&cli.agent_variable)?;

    // A bare --session must reserve its canonical metadata only after the
    // requested agent is active. Reserving first would snapshot the
    // pre-activation (usually temporary inline) configuration and make the
    // immutable identity disagree with the first turn.
    let result = async {
        if command_only_needs_supplied_session(cli) {
            let session = cli.session.as_ref().and_then(Option::as_deref);
            return Config::use_agent(config, agent, session, abort_signal.clone()).await;
        }
        match cli.session.as_ref() {
            Some(None) => {
                Config::use_agent(config, agent, None, abort_signal.clone()).await?;
                let session_id =
                    Config::reserve_new_session_id_with_abort(config, Some(&abort_signal.clone()))
                        .await?;
                config.write().use_session(Some(&session_id))
            }
            Some(Some(session)) => {
                Config::use_agent(config, agent, Some(session), abort_signal.clone()).await
            }
            None => Config::use_agent(config, agent, None, abort_signal.clone()).await,
        }
    }
    .await;

    // Local agents copy these values into their active Agent. Remote agents
    // have no local Agent object, so retain the values until their lazy NATS
    // metadata initialization snapshots them.
    if config.read().remote_agent.is_none() {
        config.write().agent_variables = None;
    }
    result
}

fn spawn_cmd_sigint_watcher(config: &GlobalConfig, abort_signal: &AbortSignal) {
    let working_mode = config.read().working_mode.clone();
    if matches!(working_mode, WorkingMode::Cmd | WorkingMode::Tui) {
        // In Cmd mode this is the turn-level interrupt. In TUI mode it is the
        // bootstrap interrupt only: it wakes configuration waits (session
        // reservation, agent activation) before the terminal is set up, and
        // `start_interactive` races the same Ctrl-C against `Tui::init`.
        // Once the terminal is in raw mode, Ctrl-C arrives as a key event
        // through crossterm, not as SIGINT, so this watcher does not touch
        // active-turn interruption.
        let abort_for_signal = abort_signal.clone();
        tokio::spawn(async move {
            while tokio::signal::ctrl_c().await.is_ok() {
                abort_for_signal.set_ctrlc();
            }
        });
    }
}

async fn handle_sync_or_list_commands(
    config: &GlobalConfig,
    cli: &Cli,
    abort_signal: &AbortSignal,
) -> Result<bool> {
    if cli.sync_models {
        let url = config.read().sync_models_url();
        Config::sync_models(&url, abort_signal.clone()).await?;
        return Ok(true);
    }
    if cli.list_models {
        for model in list_models(&config.read().clients, ModelType::Chat) {
            println!("{}", model.id());
        }
        return Ok(true);
    }
    if cli.list_agents {
        println!("{}", list_agents().join("\n"));
        return Ok(true);
    }
    if cli.list_assistant_agents {
        // Use display names for CLI output; in cluster-client mode, this omits
        // local/package agents and strips default-cluster suffix.
        let discovery = harnx_runtime::config::list_assistant_agents_for_display(&config.read());
        let agents = discovery.await;
        println!("{}", agents.join("\n"));
        return Ok(true);
    }
    if cli.list_rags {
        println!("{}", Config::list_rags().join("\n"));
        return Ok(true);
    }
    if cli.list_macros {
        println!("{}", Config::list_macros().join("\n"));
        return Ok(true);
    }
    Ok(false)
}

async fn configure_agent_and_session(
    config: &GlobalConfig,
    cli: &Cli,
    abort_signal: &AbortSignal,
) -> Result<()> {
    if cli.dry_run {
        config.write().dry_run = true;
    }
    if let Some(agent) = &cli.agent {
        activate_cli_agent(config, cli, agent, abort_signal).await?;
    } else {
        if let Some(prompt) = &cli.prompt {
            config.write().use_prompt(prompt)?;
        }
        apply_session_arg(config, cli, abort_signal).await?;
        if let Some(rag) = &cli.rag {
            Config::use_rag(config, Some(rag), abort_signal.clone()).await?;
        }
    }
    Ok(())
}

fn apply_cli_model_and_tool_options(config: &GlobalConfig, cli: &Cli) -> Result<()> {
    if let Some(model_id) = &cli.model {
        Config::switch_model(config, model_id)?;
    }
    if !cli.tool.is_empty() {
        let existing = config
            .read()
            .extract_agent()
            .use_tools()
            .unwrap_or_default();
        let mut tools: Vec<String> = existing;
        for t in &cli.tool {
            if !tools.iter().any(|v| v == t) {
                tools.push(t.clone());
            }
        }
        config.write().set_use_tools(Some(tools));
    }
    if cli.no_stream {
        config.write().stream = false;
    }
    if cli.empty_session {
        config.write().empty_session()?;
    }
    Ok(())
}

async fn start_tui_mode(
    config: &GlobalConfig,
    initial_prompt: Option<InitialPrompt>,
    session_file: Option<&Path>,
) -> Result<()> {
    if !*IS_STDOUT_TERMINAL {
        bail!("No TTY for TUI")
    }
    start_interactive(config, initial_prompt, session_file).await
}

async fn run_mode(
    config: &GlobalConfig,
    cli: &Cli,
    text: Option<String>,
    abort_signal: &AbortSignal,
) -> Result<()> {
    let is_tui = config.read().working_mode.is_tui();
    if cli.rebuild_rag {
        Config::rebuild_rag(config, abort_signal.clone()).await?;
    }
    if cli.rebuild_rag && is_tui {
        return Ok(());
    }
    if let Some(name) = &cli.macro_name {
        macro_execute(config, name, text.as_deref(), abort_signal.clone()).await?;
        return Ok(());
    }
    if is_tui {
        start_tui_mode(config, cli.initial_prompt(text), cli.session_file()).await
    } else {
        run_one_shot(config, cli, text, abort_signal.clone()).await
    }
}

async fn run(config: GlobalConfig, cli: Cli, text: Option<String>) -> Result<()> {
    let abort_signal = create_abort_signal();
    spawn_cmd_sigint_watcher(&config, &abort_signal);

    if handle_sync_or_list_commands(&config, &cli, &abort_signal).await? {
        return Ok(());
    }

    configure_agent_and_session(&config, &cli, &abort_signal).await?;

    apply_cli_model_and_tool_options(&config, &cli)?;
    if cli.info {
        let info = config.read().info()?;
        println!("{info}");
        return Ok(());
    }

    run_mode(&config, &cli, text, &abort_signal).await
}

fn ensure_active_agent(config: &Config) -> Result<()> {
    if config.agent.is_none() && config.remote_agent.is_none() {
        bail!("No agent selected. Use --agent/-a to specify an agent.");
    }
    Ok(())
}

async fn run_one_shot(
    config: &GlobalConfig,
    cli: &Cli,
    text: Option<String>,
    abort_signal: AbortSignal,
) -> Result<()> {
    let (highlight, render_options) = {
        let cfg = config.read();
        (cfg.highlight, cfg.render_options().unwrap_or_default())
    };
    let sink_handles = agent_event_sink::install_cli_agent_event_sink(
        highlight,
        render_options,
        abort_signal.clone(),
        cli.final_only,
    );
    ensure_active_agent(&config.read())?;
    if config.read().session.is_none() {
        // Ordinary Cmd new-session creation: the managed-local wait is
        // patient and this Ctrl-C signal cancels it.
        let session_id =
            Config::reserve_new_session_id_with_abort(config, Some(&abort_signal)).await?;
        config.write().use_session(Some(&session_id))?;
    }
    let input = create_input(config, text, &cli.file, abort_signal.clone()).await?;
    let aborted_check = abort_signal.clone();
    let options = oneshot_nats::InvocationOptions::new(
        abort_signal,
        cli.final_only,
        cli.timeout_secs,
        cli.token_budget,
    );
    let result = start_directive(config, input, options, sink_handles).await;
    exit_session(config, !cli.final_only)?;
    classify_one_shot_exit(result, aborted_check.aborted())
}

fn session_resume_command(config: &GlobalConfig) -> Option<String> {
    let config_read = config.read();
    let session = config_read.session.as_ref()?;
    let session_name = session.id();

    // Keep remote resumes independent of HARNX_NATS_SERVER in the next shell.
    let agent_ref = config_read
        .remote_agent
        .as_ref()
        .map(|(agent, cluster)| format!("{agent}@{cluster}"))
        .or_else(|| {
            config_read
                .agent
                .as_ref()
                .map(|agent| agent.name().to_string())
        });

    let mut args = vec!["harnx".to_string()];
    if let Some(agent) = agent_ref {
        args.push("-a".to_string());
        args.push(agent);
    }
    args.push("-s".to_string());
    args.push(session_name.to_string());

    Some(shell_words::join(args))
}

fn source_heading(source: &AgentSource) -> String {
    source.heading()
}

fn one_shot_session_heading(final_only: bool, agent: &str, session_id: &str) -> Option<String> {
    (!final_only).then(|| {
        source_heading(&AgentSource {
            agent: agent.to_string(),
            session_id: Some(session_id.to_string()),
            model: None,
        })
    })
}

struct BreakdownSections<'a> {
    first_user: &'a str,
    last_user: Option<&'a str>,
    final_response: Vec<&'a str>,
}

fn transcript_item_text(item: &TranscriptItem) -> Option<&str> {
    match item {
        TranscriptItem::UserText { text, .. }
        | TranscriptItem::AssistantText { text, .. }
        | TranscriptItem::ThoughtText(text) => Some(text),
        _ => None,
    }
}

fn select_breakdown_sections(transcript: &[TranscriptItem]) -> Option<BreakdownSections<'_>> {
    let first_user_idx = transcript
        .iter()
        .position(|item| matches!(item, TranscriptItem::UserText { .. }))?;
    let last_user_idx = transcript
        .iter()
        .rposition(|item| matches!(item, TranscriptItem::UserText { .. }))?;

    let first_user = transcript_item_text(&transcript[first_user_idx])?;
    let last_user = (last_user_idx != first_user_idx)
        .then(|| transcript_item_text(&transcript[last_user_idx]))
        .flatten();
    let final_response = transcript
        .iter()
        .skip(last_user_idx + 1)
        .filter_map(|item| match item {
            TranscriptItem::AssistantText { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();

    Some(BreakdownSections {
        first_user,
        last_user,
        final_response,
    })
}

fn render_markdown_to_stderr(render: &mut MarkdownRender, text: &str) {
    if text.is_empty() {
        return;
    }
    eprintln!("{}", render.render(text));
}

fn print_session_breakdown(
    transcript: &[TranscriptItem],
    source: &AgentSource,
    config: &GlobalConfig,
) {
    let Some(sections) = select_breakdown_sections(transcript) else {
        return;
    };

    let render_options = config.read().render_options().unwrap_or_default();
    let Ok(mut render) = MarkdownRender::init(render_options) else {
        return;
    };

    eprintln!("{}", source_heading(source));
    render_markdown_to_stderr(&mut render, sections.first_user);

    if let Some(last_user) = sections.last_user {
        eprintln!("---");
        render_markdown_to_stderr(&mut render, last_user);
    }

    if !sections.final_response.is_empty() {
        eprintln!("---");
        for text in sections.final_response {
            render_markdown_to_stderr(&mut render, text);
        }
    }
}

fn exit_session(config: &GlobalConfig, show_resume_hint: bool) -> Result<()> {
    let resume_cmd = show_resume_hint
        .then(|| session_resume_command(config))
        .flatten();
    config.write().exit_session()?;

    if let Some(cmd) = resume_cmd {
        eprintln!(
            "\n{}\n  {}",
            dimmed_text("Resume this session by running:"),
            cmd
        );
    }

    Ok(())
}

async fn start_directive(
    config: &GlobalConfig,
    mut input: Input,
    options: oneshot_nats::InvocationOptions,
    sink_handles: agent_event_sink::CliSinkHandles,
) -> Result<()> {
    crate::config::input::use_embeddings(&mut input, config, options.abort_signal().clone())
        .await?;

    let (agent, cluster, session_id) = {
        let cfg = config.read();
        let (agent, cluster) = cfg.remote_agent.clone().unwrap_or_else(|| {
            (
                cfg.agent
                    .as_ref()
                    .map(|agent| agent.name().to_string())
                    .unwrap_or_default(),
                cfg.default_cluster_key().to_string(),
            )
        });
        let session_id = cfg.session.as_ref().map(|session| session.id().to_string());
        (agent, cluster, session_id)
    };

    let local_worker = tokio::sync::Mutex::new(None);
    let activation_route = harnx_runtime::local_orchestrator::activation_route_for_cluster(
        &cluster,
        &local_worker,
        options.abort_signal().clone(),
    )
    .await?;

    let initializer = {
        let config = config.read();
        harnx_runtime::SessionInitializer::named_from_config(agent.clone(), &config)
    };
    let session = harnx_runtime::NatsSession::from_global_config(
        harnx_runtime::NatsSessionConfig {
            cluster,
            initializer,
            session_id,
            activation_route,
        },
        config,
        options.abort_signal().clone(),
    )
    .await
    .context("failed to create NATS session")?;
    if let Some(heading) =
        one_shot_session_heading(options.final_only(), &agent, session.session_id())
    {
        eprintln!("{heading}");
    }
    let sink = harnx_core::sink::current_agent_event_sink()
        .context("CLI agent event sink is not installed")?;
    let buffering_sink = Arc::new(harnx_runtime::InvocationBufferingSink::new(sink));
    let tracking_sink = Arc::new(oneshot_nats::AssistantTextTrackingSink::new(
        buffering_sink.clone(),
    ));
    let input_text = input.text();
    // Pass the tool timer tick callback only when not in final_only mode.
    let tool_timer_tick = if options.final_only() {
        None
    } else {
        Some(sink_handles.tool_timer_tick.clone())
    };
    // clear_tool_timers is now handled by RAII guard inside run_turn.
    let result = oneshot_nats::run_turn(
        &session,
        &input_text,
        tracking_sink.clone(),
        &options,
        tool_timer_tick,
        sink_handles.clear_tool_timers.clone(),
    )
    .await;
    let result = result?;
    oneshot_nats::finish_turn(
        result,
        oneshot_nats::TurnOutput {
            session_id: session.session_id(),
            buffering_sink: &buffering_sink,
            tracking_sink: &tracking_sink,
            options: &options,
        },
    )
}

async fn start_interactive(
    config: &GlobalConfig,
    initial_prompt: Option<InitialPrompt>,
    session_file: Option<&Path>,
) -> Result<()> {
    // Pre-terminal Ctrl-C must exit through cleanup, not a raw SIGINT death:
    // `Tui::init` blocks on broker acquisition/history reads before the
    // terminal is set up, so race the bootstrap Ctrl-C against it. Losing
    // side of the race is dropped, which cancels only this caller's broker
    // wait; `run_main` still awaits the broker scope shutdown on the way
    // out, so the owned child is stopped and reaped before the lock goes.
    let mut tui: Tui = tokio::select! {
        biased;
        _ = tokio::signal::ctrl_c() => {
            anyhow::bail!("interrupted before the terminal was set up")
        }
        tui = Tui::init(config) => tui?,
    };
    if let Some(path) = session_file {
        tui.keep_session_file(path);
    }
    let result = tui.run(initial_prompt).await;
    if let Some(details) = tui.exit_interrupt_error() {
        eprintln!("Warning: failed to interrupt active session while exiting ({details}).");
    }
    let source = {
        let cfg = config.read();
        AgentSource {
            agent: cfg.extract_agent().name().to_string(),
            session_id: cfg.session.as_ref().map(|s| s.id().to_string()),
            model: cfg.current_model_id(),
        }
    };
    print_session_breakdown(tui.transcript(), &source, config);
    exit_session(config, true)?;
    result
}

async fn create_input(
    config: &GlobalConfig,
    text: Option<String>,
    file: &[String],
    abort_signal: AbortSignal,
) -> Result<Input> {
    let input = if file.is_empty() {
        crate::config::input::from_str(config, &text.unwrap_or_default(), None)
    } else {
        crate::config::input::from_files_with_spinner(
            config,
            &text.unwrap_or_default(),
            file.to_vec(),
            None,
            abort_signal,
        )
        .await?
    };
    if input.is_empty() {
        bail!("No input");
    }
    Ok(input)
}

use harnx_core::logging::LogSink;
use harnx_runtime::bootstrap::setup_logger;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_delete_report_returns_error_on_revision_conflict() {
        for metadata_keys_deleted in [0, 2] {
            let result = SessionDeleteResult {
                stream_deleted: false,
                lease_deleted: false,
                metadata_keys_deleted,
                attachments_deleted: 0,
                canonical_metadata: CanonicalMetadataPurge::RevisionChanged,
            };
            let report = session_delete_report("thread", "local", &result)
                .unwrap_err()
                .to_string();
            assert!(report.starts_with("Incomplete deletion of remote session 'thread'"));
            assert!(
                report.contains("canonical metadata purge skipped because its revision changed")
            );
            assert!(report.contains(&format!("metadata_keys_deleted={metadata_keys_deleted}")));
        }
    }

    #[test]
    fn attachment_mime_helpers_handle_parameters() {
        assert!(is_text_mime("text/plain; charset=utf-8"));
        assert!(is_text_mime("application/json; charset=utf-8"));
        assert!(!is_text_mime("application/octet-stream"));
        assert_eq!(extension_for_mime("image/png"), "png");
        assert_eq!(extension_for_mime("application/unknown"), "bin");
    }

    #[test]
    fn open_temp_file_uses_mime_extension_and_persists_bytes() {
        let path = write_open_temp_file(b"hello", "text/plain; charset=utf-8").unwrap();
        assert_eq!(
            path.extension().and_then(|value| value.to_str()),
            Some("txt")
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"hello");
        std::fs::remove_file(path).unwrap();
    }

    #[derive(Default)]
    struct DumpRecordingSink(std::sync::Mutex<Vec<harnx_core::event::AgentEvent>>);

    impl AgentEventSink for DumpRecordingSink {
        fn emit(&self, event: harnx_core::event::AgentEvent) {
            self.0.lock().unwrap().push(event);
        }
    }

    #[tokio::test]
    async fn text_dump_reuses_supplied_sink_across_replay_batches() {
        use harnx_core::event::{AgentEvent, ModelEvent, ToolEvent};
        use harnx_core::session::{SessionLogEntry, ToolOutput};
        use harnx_core::tool::ToolCall;

        let call = ToolCall::new(
            "bash_exec".into(),
            serde_json::json!({"command": "cargo build"}),
            Some("call-1".into()),
            None,
        );
        let call_entries = vec![(
            1,
            SessionLogEntry::ToolCalls {
                text: "Fetching the issue.".into(),
                thought: None,
                calls: vec![call],
                timestamp: None,
                fence_token: None,
            },
        )];
        let result_entries = vec![(
            2,
            SessionLogEntry::ToolResults {
                handoff_selection: None,
                results: vec![ToolOutput {
                    id: Some("call-1".into()),
                    name: "bash_exec".into(),
                    output: serde_json::json!({"exit_code": 0}),
                    markdown: None,
                    content: vec![],
                    switch_agent: None,
                    user_surfaces: Vec::new(),
                    coalesce_key: None,
                }],
                timestamp: None,
            },
        )];
        let recording = Arc::new(DumpRecordingSink::default());
        let sink: Arc<dyn AgentEventSink> = recording.clone();
        let args = session_dump::tests::dump_args();
        let renderer = session_dump::DumpRenderer::new(&args, HashMap::new(), sink);

        renderer.replay(&call_entries, 0).unwrap();
        renderer.replay(&result_entries, 0).unwrap();

        let events = recording.0.lock().unwrap();
        assert_eq!(events.len(), 4);
        assert!(matches!(
            &events[0],
            AgentEvent::Tool(ToolEvent::Started { id, .. }) if id == "call-1"
        ));
        assert!(matches!(
            &events[1],
            AgentEvent::Model(ModelEvent::MessageChunk { .. })
        ));
        assert!(matches!(
            &events[3],
            AgentEvent::Tool(ToolEvent::Completed { id, .. }) if id == "call-1"
        ));
    }

    #[tokio::test]
    async fn check_loop_detection_rejects_yaml_before_reading_the_session() {
        let error =
            run_check_loop_detection("sess", "agent", &harnx_runtime::config::SessionFormat::Yaml)
                .await
                .unwrap_err();

        assert_eq!(
            error.to_string(),
            "--check-loop-detection supports --format text or --format json"
        );
    }

    #[test]
    fn one_shot_accepts_cluster_mode_bare_agent_selection() {
        let config = Config {
            agent: None,
            remote_agent: Some(("assistant".to_string(), "remote".to_string())),
            nats_routing: harnx_runtime::config::NatsRouting::Cluster("remote".to_string()),
            ..Config::default()
        };

        ensure_active_agent(&config).expect("remote selection must satisfy one-shot gate");
    }

    #[test]
    fn one_shot_rejects_missing_agent_selection() {
        let error = ensure_active_agent(&Config::default())
            .expect_err("missing local and remote agents must be rejected");
        assert_eq!(
            error.to_string(),
            "No agent selected. Use --agent/-a to specify an agent."
        );
    }

    #[test]
    fn classify_one_shot_exit_passes_an_invocation_limit_error_through_unchanged() {
        let error = anyhow::Error::from(oneshot_nats::InvocationLimitReached);
        let result: Result<()> = classify_one_shot_exit(Err(error), true);

        let error = result.expect_err("an invocation-limit error must still be an error");
        assert!(
            invocation_limit_reached(&error),
            "must still be recognizable as an invocation limit downstream"
        );
    }

    #[test]
    fn classify_one_shot_exit_passes_any_other_error_through_with_its_own_text() {
        let result: Result<()> = classify_one_shot_exit(Err(anyhow::anyhow!("boom")), true);

        let error = result.expect_err("an error must stay an error");
        assert_eq!(error.to_string(), "boom");
    }

    #[test]
    fn classify_one_shot_exit_normalizes_an_aborted_ok_result() {
        let result = classify_one_shot_exit(Ok(()), true);

        let error = result.expect_err("an Ok result reached while aborted must become an error");
        assert_eq!(error.to_string(), "interrupted by user");
    }

    #[test]
    fn classify_one_shot_exit_leaves_an_unaborted_ok_result_alone() {
        assert_eq!(classify_one_shot_exit(Ok(42), false).unwrap(), 42);
    }

    #[test]
    fn one_shot_heading_identifies_root_agent_and_session() {
        assert_eq!(
            one_shot_session_heading(false, "coding/coder", "session-123").as_deref(),
            Some("> coding/coder ▸ session-123")
        );
    }

    #[test]
    fn final_only_suppresses_one_shot_heading() {
        assert_eq!(
            one_shot_session_heading(true, "coding/coder", "session-123"),
            None
        );
    }

    fn user_text(text: &str) -> TranscriptItem {
        TranscriptItem::UserText {
            text: text.to_string(),
            seq: None,
            timestamp: None,
        }
    }

    fn assistant_text(text: &str) -> TranscriptItem {
        TranscriptItem::AssistantText {
            text: text.to_string(),
            seq: None,
            timestamp: None,
            rendered_cache: None,
        }
    }

    fn thought_text(text: &str) -> TranscriptItem {
        TranscriptItem::ThoughtText(text.to_string())
    }

    fn system_text(text: &str) -> TranscriptItem {
        TranscriptItem::SystemText(text.to_string())
    }

    #[test]
    fn select_breakdown_sections_returns_none_for_empty_transcript() {
        assert!(select_breakdown_sections(&[]).is_none());
    }

    #[test]
    fn select_breakdown_sections_with_single_user_message_has_no_last_or_final_response() {
        let transcript = vec![user_text("hello")];

        let sections = select_breakdown_sections(&transcript).unwrap();

        assert_eq!(sections.first_user, "hello");
        assert_eq!(sections.last_user, None);
        assert!(sections.final_response.is_empty());
    }

    #[test]
    fn select_breakdown_sections_with_multiple_user_messages_sets_first_and_last() {
        let transcript = vec![
            user_text("first"),
            assistant_text("mid-response"),
            user_text("last"),
        ];

        let sections = select_breakdown_sections(&transcript).unwrap();

        assert_eq!(sections.first_user, "first");
        assert_eq!(sections.last_user, Some("last"));
        assert!(sections.final_response.is_empty());
    }

    #[test]
    fn select_breakdown_sections_collects_trailing_assistant_text_only() {
        let transcript = vec![
            user_text("question"),
            user_text("follow-up"),
            assistant_text("answer"),
            thought_text("thinking"),
        ];

        let sections = select_breakdown_sections(&transcript).unwrap();

        assert_eq!(sections.final_response, vec!["answer"]);
    }

    #[test]
    fn select_breakdown_sections_excludes_non_response_items_from_final_response() {
        let transcript = vec![
            user_text("question"),
            user_text("last prompt"),
            system_text("noise"),
            assistant_text("answer"),
            system_text("more noise"),
            thought_text("thinking"),
        ];

        let sections = select_breakdown_sections(&transcript).unwrap();

        assert_eq!(sections.final_response, vec!["answer"]);
    }

    #[test]
    fn select_breakdown_sections_with_immediate_exit_has_empty_final_response() {
        let transcript = vec![user_text("first"), user_text("last")];

        let sections = select_breakdown_sections(&transcript).unwrap();

        assert_eq!(sections.first_user, "first");
        assert_eq!(sections.last_user, Some("last"));
        assert!(sections.final_response.is_empty());
    }
}

#[cfg(test)]
mod resume_tests {
    use super::*;
    use harnx_runtime::config::session::Session;

    fn make_config(session: Option<Session>) -> GlobalConfig {
        let config = Config {
            session,
            ..Default::default()
        };
        Arc::new(ConfigLock::new(config))
    }

    fn session_with_message(id: &str) -> Session {
        let mut session = Session {
            id: id.to_string(),
            ..Default::default()
        };
        session.messages.push(crate::client::Message::default());
        session
    }

    #[test]
    fn returns_none_when_no_session() {
        let config = make_config(None);
        assert!(session_resume_command(&config).is_none());
    }

    #[test]
    fn returns_command_for_empty_reserved_session() {
        let config = make_config(Some(Session {
            id: "test".to_string(),
            ..Default::default()
        }));
        assert_eq!(session_resume_command(&config).unwrap(), "harnx -s test");
    }

    #[test]
    fn returns_command_for_plain_named_session() {
        let session = session_with_message("my-session");
        let config = make_config(Some(session));
        assert_eq!(
            session_resume_command(&config).unwrap(),
            "harnx -s my-session"
        );
    }

    #[test]
    fn includes_agent_when_set_in_session() {
        let session = session_with_message("my-session");
        let mut agent = crate::config::Agent::default();
        agent.set_name("my-agent");

        let config = Config {
            agent: Some(agent),
            session: Some(session),
            ..Default::default()
        };
        let config = Arc::new(ConfigLock::new(config));

        assert_eq!(
            session_resume_command(&config).unwrap(),
            "harnx -a my-agent -s my-session"
        );
    }

    #[test]
    fn remote_session_resume_command_keeps_explicit_cluster() {
        let config = Config {
            remote_agent: Some(("reviewer".to_string(), "prod".to_string())),
            session: Some(session_with_message("review-12345")),
            ..Config::default()
        };
        let config = Arc::new(ConfigLock::new(config));

        assert_eq!(
            session_resume_command(&config).unwrap(),
            "harnx -a reviewer@prod -s review-12345"
        );
    }

    #[test]
    fn returns_agent_and_session_in_resume_command() {
        // Test with UUID-like anonymous session and agent
        let session = session_with_message("550e8400-e29b-41d4-a716-446655440000");
        let mut agent = crate::config::Agent::default();
        agent.set_name("atlas");

        let config = Config {
            agent: Some(agent),
            session: Some(session),
            ..Default::default()
        };
        let config = Arc::new(ConfigLock::new(config));

        assert_eq!(
            session_resume_command(&config).unwrap(),
            "harnx -a atlas -s 550e8400-e29b-41d4-a716-446655440000"
        );
    }

    #[test]
    fn shell_quotes_names_with_spaces() {
        let session = session_with_message("my session");
        let mut agent = crate::config::Agent::default();
        agent.set_name("my agent");

        let config = Config {
            agent: Some(agent),
            session: Some(session),
            ..Default::default()
        };
        let config = Arc::new(ConfigLock::new(config));

        assert_eq!(
            session_resume_command(&config).unwrap(),
            "harnx -a 'my agent' -s 'my session'"
        );
    }
}

#[cfg(test)]
mod tests_list_sessions_routing {
    use super::*;

    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct EnvGuard {
        previous: Option<std::ffi::OsString>,
    }

    impl EnvGuard {
        fn set_nats_server(value: Option<&str>) -> Self {
            let previous = std::env::var_os(harnx_runtime::config::HARNX_NATS_SERVER_ENV);
            unsafe {
                match value {
                    Some(value) => {
                        std::env::set_var(harnx_runtime::config::HARNX_NATS_SERVER_ENV, value)
                    }
                    None => std::env::remove_var(harnx_runtime::config::HARNX_NATS_SERVER_ENV),
                }
            }
            Self { previous }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            unsafe {
                match &self.previous {
                    Some(value) => {
                        std::env::set_var(harnx_runtime::config::HARNX_NATS_SERVER_ENV, value)
                    }
                    None => std::env::remove_var(harnx_runtime::config::HARNX_NATS_SERVER_ENV),
                }
            }
        }
    }

    fn session_meta(id: &str) -> SessionMeta {
        SessionMeta {
            parent_session_id: None,
            id: id.to_string(),
            session_id: Some(id.to_string()),
            agent_name: Some("reviewer".into()),
            title: None,
            modified: None,
            contexts: vec![],
            user_id: None,
            unread: false,
        }
    }

    /// Routing decision: no remote agent → Local
    /// This test will fail if routing logic regresses to unconditionally use remote.
    #[test]
    fn test_routing_local_when_no_remote_agent() {
        harnx_core::require_nextest();
        let _lock = ENV_LOCK.lock().unwrap_or_else(|poison| poison.into_inner());
        let _env = EnvGuard::set_nats_server(None);
        let config = Config {
            nats_routing: harnx_runtime::config::nats_routing_from_env(),
            ..Config::default()
        };
        let target = resolve_list_sessions_target(&config);
        assert_eq!(config.default_cluster_key(), "__local__");
        assert_eq!(target, ListSessionsTarget::Local);
    }

    #[test]
    fn cluster_mode_routes_bare_agents_to_configured_default_cluster() {
        harnx_core::require_nextest();
        let _lock = ENV_LOCK.lock().unwrap_or_else(|poison| poison.into_inner());
        let _env = EnvGuard::set_nats_server(Some("remote"));
        let root = tempfile::tempdir().expect("temp config dir");
        let servers_dir = root.path().join("nats_servers");
        std::fs::create_dir(&servers_dir).expect("create nats_servers dir");
        std::fs::write(
            servers_dir.join("remote.yaml"),
            "url: nats://127.0.0.1:65535\n",
        )
        .expect("write remote cluster config");
        let config = Config {
            nats_servers: Config::load_nats_servers_from_dir(&servers_dir)
                .expect("load remote cluster config"),
            nats_routing: harnx_runtime::config::nats_routing_from_env(),
            ..Config::default()
        };

        assert_eq!(config.default_cluster_key(), "remote");
        assert_eq!(config.nats_server("remote").unwrap().name, "remote");
        assert_eq!(
            resolve_list_sessions_target(&config),
            ListSessionsTarget::Remote {
                cluster: "remote".to_string()
            }
        );
    }

    /// Routing decision: remote agent set → Remote with correct cluster
    /// This test will fail if routing logic regresses to unconditionally use local
    /// or if cluster extraction is broken.
    #[test]
    fn test_routing_remote_when_remote_agent_set() {
        let config = Config {
            remote_agent: Some(("my-agent".to_string(), "my-cluster".to_string())),
            ..Config::default()
        };
        let target = resolve_list_sessions_target(&config);
        assert_eq!(
            target,
            ListSessionsTarget::Remote {
                cluster: "my-cluster".to_string()
            }
        );
    }

    /// Routing decision: cluster extraction preserves full cluster name
    #[test]
    fn test_routing_remote_extracts_cluster_correctly() {
        let test_cases = [
            ("agent", "nats://localhost:4222"),
            ("worker", "production-cluster"),
            ("remote-agent", "cluster.with.dots.example.com"),
        ];

        for (agent, cluster) in test_cases {
            let config = Config {
                remote_agent: Some((agent.to_string(), cluster.to_string())),
                ..Config::default()
            };
            let target = resolve_list_sessions_target(&config);
            match target {
                ListSessionsTarget::Remote { cluster: extracted } => {
                    assert_eq!(extracted, cluster, "cluster mismatch for agent '{agent}'");
                }
                ListSessionsTarget::Local => {
                    panic!("Expected Remote target for agent '{agent}', got Local");
                }
            }
        }
    }

    /// Output formatting: one session ID per line
    /// This test will fail if the formatting changes (e.g., comma-separated).
    #[test]
    fn test_output_format_one_id_per_line() {
        let sessions = [session_meta("session-1"), session_meta("session-2")];
        let output = format_sessions_for_output(&sessions);
        assert_eq!(output, "reviewer\tsession-1\nreviewer\tsession-2");
    }

    #[test]
    fn duplicate_session_ids_show_their_owners() {
        let mut alpha = session_meta("review-12345");
        alpha.agent_name = Some("alpha".into());
        let mut beta = alpha.clone();
        beta.agent_name = Some("beta".into());
        assert_eq!(
            format_sessions_for_output(&[alpha, beta]),
            "alpha\treview-12345\nbeta\treview-12345"
        );
    }

    /// Output formatting: empty sessions → empty string
    #[test]
    fn test_output_format_empty_sessions() {
        let sessions: Vec<SessionMeta> = vec![];
        let output = format_sessions_for_output(&sessions);
        assert_eq!(output, "");
    }

    /// Output formatting: single session → single line (no trailing newline)
    #[test]
    fn test_output_format_single_session() {
        let sessions = [session_meta("only-session")];
        let output = format_sessions_for_output(&sessions);
        assert_eq!(output, "reviewer\tonly-session");
    }

    /// Remote list outcome: empty sessions → Print("") (not an error)
    /// Regression guard: empty result is valid output, not an error condition.
    #[test]
    fn test_remote_list_outcome_empty_ok() {
        let result: Result<Vec<SessionMeta>, anyhow::Error> = Ok(vec![]);
        let outcome = remote_list_outcome(result, false);
        assert_eq!(outcome, ListSessionsOutcome::Print(String::new()));
    }

    /// Remote list outcome: Ok with sessions → Print with one id per line
    #[test]
    fn test_remote_list_outcome_ok_with_sessions() {
        let sessions = vec![session_meta("sess-a"), session_meta("sess-b")];
        let result: Result<Vec<SessionMeta>, anyhow::Error> = Ok(sessions);
        let outcome = remote_list_outcome(result, false);
        assert_eq!(
            outcome,
            ListSessionsOutcome::Print("reviewer\tsess-a\nreviewer\tsess-b".to_string())
        );
    }

    #[test]
    fn session_list_json_has_every_field() {
        use harnx_core::execution_context::ExecutionContextObservation;

        assert_eq!(format_sessions_as_json(&[]).unwrap(), "[]");

        let directory = tempfile::tempdir().unwrap();
        let context = ExecutionContextObservation::observe(directory.path(), directory.path());
        let mut child = session_meta("child");
        child.title = Some("Fix \"it\"".to_string());
        child.parent_session_id = Some("parent".to_string());
        child.modified = Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1));
        child.contexts = vec![context.clone()];
        let mut inline = session_meta("inline");
        inline.agent_name = None;
        inline.modified = None;

        let json = format_sessions_as_json(&[child, inline]).unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&json).unwrap(),
            serde_json::json!([
                {
                    "agent": "reviewer",
                    "session_id": "child",
                    "title": "Fix \"it\"",
                    "updated_at": "1970-01-01T00:00:01Z",
                    "parent_session_id": "parent",
                    "directory": context.working_directory,
                },
                {
                    "agent": null,
                    "session_id": "inline",
                    "title": null,
                    "updated_at": null,
                    "parent_session_id": null,
                    "directory": null,
                },
            ])
        );
    }

    /// Remote list outcome: Err → Error (error is surfaced, NOT swallowed).
    /// Regression guard: if this test fails, it means errors are being silently
    /// converted to empty-success (the bug we're preventing).
    #[test]
    fn test_remote_list_outcome_error() {
        let error = anyhow::anyhow!("connection refused");
        let result: Result<Vec<SessionMeta>, anyhow::Error> = Err(error);
        let outcome = remote_list_outcome(result, false);
        // Critical: must be Error variant, NOT Print("")
        match outcome {
            ListSessionsOutcome::Error(msg) => {
                assert!(
                    msg.contains("connection refused"),
                    "error message preserved"
                );
            }
            ListSessionsOutcome::Print(_) => {
                panic!("regression: error was swallowed into Print variant!");
            }
        }
    }
}
