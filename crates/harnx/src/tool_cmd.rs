use crate::cli::Cli;
use crate::main_runtime::CommandInterrupt;
use anyhow::{ensure, Context, Result};
use harnx_core::abort::{wait_abort_signal, AbortSignal};
use harnx_runtime::{
    config::WorkingMode,
    local_orchestrator::activation_route_for_cluster_with_timeout,
    nats_worker::tool_reservation::ToolReservationView,
    operator_tools::{
        cli::{
            reservation_claims, run_named_tool_command, run_reserved_tool_command, NamedToolTarget,
            ToolCommandExecution,
        },
        BashToolSelection, OperatorToolCommand, OperatorToolReply,
    },
    tool_reservation_client::ToolReservationHandle,
};
mod bash_streams;

use std::{future::Future, sync::Arc, time::Duration};

fn validate(command: &OperatorToolCommand) -> Result<()> {
    if let OperatorToolCommand::Call { args_json, .. } = command {
        let args: serde_json::Value =
            serde_json::from_str(args_json).context("Invalid tool argument JSON")?;
        ensure!(args.is_object(), "Tool arguments must be a JSON object");
    }
    Ok(())
}

/// Build the operator Bash command for `harnx call bash` (#2630).
///
/// Called before configuration or worker startup, so a Bash script that does not
/// parse fails here with a clear error instead of after claims were made.
/// Any `--tools`, `--tool` or `-t` presence selects explicit mode — even when
/// the selectors resolve to nothing — and disables inference. Without them
/// the literal command names come from bounded static analysis; they are
/// exact names, never selectors.
fn inference_warning(opaque: bool, wrappers_present: bool) -> Option<&'static str> {
    (opaque || wrappers_present).then_some(
        "Warning: Bash tool inference may be incomplete; pass --tools to select tools explicitly.",
    )
}

pub(crate) fn call_bash_command(
    cli: &Cli,
    args: &crate::cli::CallBashArgs,
) -> Result<OperatorToolCommand> {
    let explicit = !args.tools.is_empty() || !cli.tool.is_empty();
    // Brace-aware comma splitting: commas inside `{...}` are selector content
    // (e.g. fs_{read_file,write_file}), same as agent configuration.
    let mut selectors = Vec::new();
    for entry in cli.tool.iter().chain(&args.tools) {
        for selector in harnx_core::agent_config::split_tool_selectors(entry) {
            let selector = selector.trim();
            if !selector.is_empty() && !selectors.iter().any(|s| s == selector) {
                selectors.push(selector.to_string());
            }
        }
    }
    let selection = if explicit {
        BashToolSelection::Explicit { selectors }
    } else {
        let inference = harnx_script::tool_inference::infer_script_tools(&args.script)
            .map_err(anyhow::Error::msg)?;
        if let Some(warning) = inference_warning(inference.opaque, !inference.wrappers.is_empty()) {
            eprintln!("{warning}");
        }
        BashToolSelection::Inferred {
            names: inference.names,
        }
    };
    Ok(OperatorToolCommand::Bash {
        script: args.script.clone(),
        selection,
    })
}

fn reservation_view(command: &OperatorToolCommand) -> ToolReservationView {
    let selector = match command {
        OperatorToolCommand::Info { name } | OperatorToolCommand::Call { name, .. } => name.clone(),
        OperatorToolCommand::List { pattern } => pattern.clone().unwrap_or_else(|| "*".into()),
        // Startup claims only; the worker still owns admission (#2630 task 4).
        // Inferred names are exact literals, never expanded selectors.
        OperatorToolCommand::Bash { selection, .. } => {
            let use_tools = match selection {
                BashToolSelection::Inferred { names } => names.clone(),
                BashToolSelection::Explicit { selectors } => selectors.clone(),
                // Session mode is TUI-only and never reaches this CLI path.
                BashToolSelection::Session => Vec::new(),
            };
            return ToolReservationView {
                package: None,
                use_tools,
            };
        }
    };
    ToolReservationView {
        package: None,
        use_tools: vec![selector],
    }
}

/// Default post-readiness budget for worker activation and tool reservation
/// startup. Separate from acquisition: `WorkerBroker::managed` waits patiently
/// for the broker before this budget starts.
const WORKER_ACTIVATION_BUDGET: Duration = Duration::from_secs(120);

/// Test-only budget seam: `HARNX_TEST_WORKER_ACTIVATION_TIMEOUT_MS` shrinks
/// the activation/reservation cutoff so e2e tests can prove it fires after
/// readiness without multi-second sleeps. The acquisition boundary is
/// unchanged, and production never sets the variable.
fn worker_activation_budget() -> Duration {
    harnx_runtime::utils::test_env_duration_ms(
        "HARNX_TEST_WORKER_ACTIVATION_TIMEOUT_MS",
        WORKER_ACTIVATION_BUDGET,
    )
}

/// Timeout/cancellation does not replay calls. Retain full output if cancellation
/// completes with a result, but never turn an unknown outcome into exit status 0.
async fn bounded_operation(
    operation: impl Future<Output = Result<OperatorToolReply>>,
    timeout: Duration,
    abort: &AbortSignal,
) -> Result<OperatorToolReply> {
    tokio::pin!(operation);
    let reason = tokio::select! {
        biased;
        result = &mut operation => return result,
        _ = wait_abort_signal(abort) => "Operator tool command cancelled; outcome may be unknown",
        _ = tokio::time::sleep(timeout) => "Operator tool command timed out; outcome may be unknown",
    };
    abort.set_ctrlc();
    let mut reply = tokio::time::timeout(Duration::from_secs(10), &mut operation)
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or(OperatorToolReply {
            output: String::new(),
            error: None,
            error_kind: None,
        });
    reply.error = Some(reason.into());
    Ok(reply)
}

pub(crate) async fn execute(
    cli: &Cli,
    command: OperatorToolCommand,
    json: bool,
    abort: &AbortSignal,
) -> Result<OperatorToolReply> {
    // Reject JSON before loading configuration or starting any worker/tool process.
    validate(&command)?;
    let CallerSelection {
        config,
        named,
        cluster,
    } = tokio::select! {
        biased;
        _ = wait_abort_signal(abort) => anyhow::bail!("interrupted by user"),
        caller = resolve_caller(cli) => caller?,
    };
    let supervisor = Arc::new(tokio::sync::Mutex::new(None));
    // Broker acquisition is patient and cancellable via the abort signal; only
    // the worker operation after readiness is bounded by this budget.
    // Test-only seam: `HARNX_TEST_WORKER_ACTIVATION_TIMEOUT_MS` shrinks the
    // cutoff so e2e tests can prove it fires without multi-second sleeps.
    let route = activation_route_for_cluster_with_timeout(
        &cluster,
        &supervisor,
        abort.clone(),
        worker_activation_budget(),
    )
    .await?;
    let timeout = Duration::from_secs(
        cli.timeout_secs
            .filter(|seconds| *seconds > 0)
            .unwrap_or(600),
    );
    let execution = ToolCommandExecution {
        command: &command,
        json,
        abort,
        bash_timeout_secs: cli.timeout_secs.filter(|seconds| *seconds > 0),
    };
    let result = if let Some((agent, cluster)) = named {
        bounded_operation(
            run_named_tool_command(
                &config,
                NamedToolTarget {
                    agent: &agent,
                    cluster: &cluster,
                    route,
                },
                execution,
            ),
            timeout,
            abort,
        )
        .await
    } else {
        execute_reserved(config, route, execution, timeout).await
    };
    // Reservation release precedes local worker teardown.
    supervisor.lock().await.take();
    result
}

pub(crate) struct CallerSelection {
    pub(crate) config: harnx_runtime::config::Config,
    pub(crate) named: Option<(String, String)>,
    pub(crate) cluster: String,
}

pub(crate) async fn resolve_caller(cli: &Cli) -> Result<CallerSelection> {
    let mut config = tokio::time::timeout(
        Duration::from_secs(60),
        crate::init_frontend_config(WorkingMode::Cmd, true),
    )
    .await
    .context("Tool command configuration timed out")??;
    // This command chooses its own caller; neither active nor default agents apply.
    config.agent = None;
    config.remote_agent = None;
    config.session = None;
    let named = cli
        .agent
        .as_deref()
        .map(|agent| config.resolve_session_agent(agent))
        .transpose()?;
    let cluster = named
        .as_ref()
        .map(|(_, cluster)| cluster.as_str())
        .unwrap_or_else(|| config.default_cluster_key())
        .to_owned();
    // Make the captured route authoritative for discovery and reservation renewal.
    if cluster != harnx_runtime::config::LOCAL_CLUSTER_KEY {
        config.nats_server(&cluster)?;
        config.nats_routing = harnx_runtime::config::NatsRouting::Cluster(cluster.clone());
    }
    Ok(CallerSelection {
        config,
        named,
        cluster,
    })
}

async fn execute_reserved(
    config: harnx_runtime::config::Config,
    route: harnx_runtime::SessionActivationRoute,
    execution: ToolCommandExecution<'_>,
    timeout: Duration,
) -> Result<OperatorToolReply> {
    let view = reservation_view(execution.command);
    let claims = reservation_claims(&config, execution.command, &view);
    let mut reservation = tokio::time::timeout(
        worker_activation_budget(),
        ToolReservationHandle::open(config, route, claims),
    )
    .await
    .context("Tool reservation startup timed out")??;
    let result = bounded_operation(
        run_reserved_tool_command(&reservation, &view, execution),
        timeout,
        execution.abort,
    )
    .await;
    let cleanup = reservation.close().await;
    match (result, cleanup) {
        (Ok(mut reply), Err(error)) => {
            reply.error = Some(format!("Tool reservation cleanup failed: {error:#}"));
            Ok(reply)
        }
        (Err(error), Err(cleanup)) => {
            Err(error.context(format!("Tool reservation cleanup also failed: {cleanup:#}")))
        }
        (result, Ok(())) => result,
    }
}

pub(crate) async fn run(
    cli: &Cli,
    command: OperatorToolCommand,
    json: bool,
    interrupt: &CommandInterrupt,
) -> Result<u8> {
    let is_bash = matches!(command, OperatorToolCommand::Bash { .. });
    let reply = execute(cli, command, json, interrupt.handle_in_command())
        .await
        .unwrap_or_else(|error| OperatorToolReply {
            output: String::new(),
            error: Some(format!("{error:#}")),
            error_kind: None,
        });
    if is_bash && !json {
        if let Some(code) = bash_streams::print(&reply) {
            return Ok(code);
        }
    }
    let failed = reply.error.is_some();
    if !reply.output.is_empty() {
        println!("{}", reply.output);
    } else if json {
        // Metadata/discovery/protocol failures have no provider result. Keep stdout
        // parseable without replacing actual tool error or partial result payloads.
        println!(
            "{}",
            serde_json::json!({"isError": true, "error": reply.error})
        );
    }
    if let Some(error) = reply.error {
        eprintln!("error: {error}");
    }
    Ok(u8::from(failed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use harnx_core::abort::create_abort_signal;

    #[test]
    fn virtual_view_never_uses_a_default_agent() {
        assert_eq!(
            reservation_view(&OperatorToolCommand::List { pattern: None }).use_tools,
            ["*"]
        );
        assert_eq!(
            reservation_view(&OperatorToolCommand::List {
                pattern: Some("fs_*".into())
            })
            .use_tools,
            ["fs_*"]
        );
        let view = reservation_view(&OperatorToolCommand::Info {
            name: "fs_read".into(),
        });
        assert_eq!(view.use_tools, ["fs_read"]);
        assert_eq!(view.package, None);
    }

    #[test]
    fn bash_reservation_claims_follow_selection_without_inference() {
        // Startup claims only; the worker still owns admission (#2630 task 4).
        let view = reservation_view(&OperatorToolCommand::Bash {
            script: "fs_read a".into(),
            selection: BashToolSelection::Inferred {
                names: vec!["fs_read".into()],
            },
        });
        assert_eq!(view.use_tools, ["fs_read"]);
        let view = reservation_view(&OperatorToolCommand::Bash {
            script: "fs_read a".into(),
            selection: BashToolSelection::Explicit {
                selectors: vec!["fs_*".into()],
            },
        });
        assert_eq!(view.use_tools, ["fs_*"]);
        // Explicit-but-empty claims nothing: inference stays disabled and
        // there is no wildcard fallback.
        let view = reservation_view(&OperatorToolCommand::Bash {
            script: "fs_read a".into(),
            selection: BashToolSelection::Explicit { selectors: vec![] },
        });
        assert!(view.use_tools.is_empty());
    }
    #[test]
    fn arguments_are_object_json_before_runtime_setup() {
        for args in ["null", "[]", "1", "true", "{bad"] {
            assert!(validate(&OperatorToolCommand::Call {
                name: "fs_read".into(),
                args_json: args.into(),
                tool_input: None,
            })
            .is_err());
        }
        validate(&OperatorToolCommand::Call {
            name: "fs_read".into(),
            args_json: r#"{"path":"a b", "quote":"\""}"#.into(),
            tool_input: None,
        })
        .unwrap();
    }
    #[tokio::test]
    async fn timeout_retains_partial_output_and_cancels() {
        let abort = create_abort_signal();
        let operation = async {
            wait_abort_signal(&abort).await;
            Ok(OperatorToolReply {
                output: r#"{"partial":true,"data":[1]}"#.into(),
                error: None,
                error_kind: None,
            })
        };
        let reply = bounded_operation(operation, Duration::from_millis(1), &abort)
            .await
            .unwrap();
        assert!(abort.aborted());
        assert!(reply.error.unwrap().contains("timed out"));
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&reply.output).unwrap()["data"],
            serde_json::json!([1])
        );
    }

    /// Parse a `call bash` argv and return (global --tool entries, subcommand
    /// args), avoiding Cli's lack of Clone.
    fn bash_cli(
        tools: &[&str],
        global_tool: &[&str],
        script: &str,
    ) -> (Vec<String>, crate::cli::CallBashArgs) {
        let mut argv: Vec<&str> = vec!["harnx"];
        for value in global_tool {
            argv.extend(["--tool", value]);
        }
        argv.extend(["call", "bash", script]);
        for entry in tools {
            argv.extend(["--tools", entry]);
        }
        argv.push("--json");
        let cli = Cli::try_parse_from(argv).expect("call bash grammar");
        let legacy = cli.tool.clone();
        let Some(crate::cli::Commands::Call(call)) = cli.command else {
            panic!("expected call command");
        };
        let crate::cli::CallSubcommands::Bash(args) = call.command else {
            panic!("expected call bash");
        };
        (legacy, args)
    }

    fn bash_command(
        (legacy, args): &(Vec<String>, crate::cli::CallBashArgs),
    ) -> Result<OperatorToolCommand> {
        let cli = Cli::try_parse_from(
            std::iter::once("harnx".to_string()).chain(
                legacy
                    .iter()
                    .flat_map(|value| ["--tool".to_string(), value.clone()]),
            ),
        )
        .expect("global tool flags parse");
        call_bash_command(&cli, args)
    }

    #[test]
    fn call_bash_infers_literal_names_without_explicit_selectors() {
        let parsed = bash_cli(&[], &[], "echo hi");
        let command = bash_command(&parsed).unwrap();
        assert_eq!(
            command,
            OperatorToolCommand::Bash {
                script: "echo hi".into(),
                selection: BashToolSelection::Inferred {
                    names: vec!["echo".into()]
                }
            }
        );
    }

    #[test]
    fn call_bash_explicit_tools_are_brace_aware_deduplicated_and_trimmed() {
        // Repeated --tools entries, comma lists and nested braces all merge;
        // commas inside fs_{read,write} are selector content, not separators.
        let parsed = bash_cli(&["fs_read, fs_{read,write}", "toolset_a"], &[], "echo hi");
        let command = bash_command(&parsed).unwrap();
        assert_eq!(
            command,
            OperatorToolCommand::Bash {
                script: "echo hi".into(),
                selection: BashToolSelection::Explicit {
                    selectors: vec![
                        "fs_read".into(),
                        "fs_{read,write}".into(),
                        "toolset_a".into()
                    ]
                }
            }
        );
    }

    #[test]
    fn call_bash_legacy_tool_flag_is_additive_explicit_selection() {
        // The existing hidden global --tool/-t stays compatible and additive
        // with --tools; either presence disables inference.
        let parsed = bash_cli(&["from_tools"], &["legacy_tool"], "echo hi");
        let command = bash_command(&parsed).unwrap();
        assert_eq!(
            command,
            OperatorToolCommand::Bash {
                script: "echo hi".into(),
                selection: BashToolSelection::Explicit {
                    selectors: vec!["legacy_tool".into(), "from_tools".into()]
                }
            }
        );
    }

    #[test]
    fn call_bash_explicit_empty_disables_inference() {
        // `--tools ''` resolves to no selectors but is still explicit: a pure
        // shell run that must not fall back to inference.
        let parsed = bash_cli(&[""], &[], "echo hi");
        let command = bash_command(&parsed).unwrap();
        assert_eq!(
            command,
            OperatorToolCommand::Bash {
                script: "echo hi".into(),
                selection: BashToolSelection::Explicit { selectors: vec![] }
            }
        );
    }

    #[test]
    fn inference_warning_covers_opaque_and_wrappers_only() {
        let warning = Some(
            "Warning: Bash tool inference may be incomplete; pass --tools to select tools explicitly.",
        );
        assert_eq!(inference_warning(true, false), warning);
        assert_eq!(inference_warning(false, true), warning);
        assert_eq!(inference_warning(false, false), None);
    }

    #[test]
    fn call_bash_parse_failure_is_a_clear_error_before_startup() {
        // `if then` does not parse: a clear error, not an empty selection.
        let parsed = bash_cli(&[], &[], "if then");
        let error = bash_command(&parsed).unwrap_err().to_string();
        assert!(error.contains("cannot analyze bash script"), "{error}");
        // Explicit mode never analyzes the script for selection, so it must
        // not fail here; the worker still refuses to run a broken script.
        let parsed = bash_cli(&["fs_read"], &[], "if then");
        assert!(bash_command(&parsed).is_ok());
    }
}
