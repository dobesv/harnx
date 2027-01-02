use anyhow::{Context, Result};
use clap::Parser;
use harnx_k8s_sandbox_tools::leader_election::{
    run_lease_gated_idle_watcher, IdleWatcher, LeaseGatedWatcherConfig, SessionDisconnect,
};
use harnx_k8s_sandbox_tools::{
    filter_toolsets, log_settings, sandbox_toolsets_with_names, telemetry_options,
    KubernetesSandboxApi, McpCaller, McpCallerConfig, SandboxManager, SandboxManagerConfig,
    SandboxPorts, SandboxStorage, SandboxToolsetNames, StreamableHttpMcpCaller,
};
use harnx_nats_common::connect::{NatsConnection, NatsEndpoint};
use harnx_runtime::nats_session_metadata::SessionMetadataStore;
use harnx_toolset_server::{
    compile_enable_globs, serve_many_with_shutdown_and_filter, RegistrationShutdown, ServeLifecycle,
};
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Parser)]
#[command(about = "Expose Kubernetes Agent Sandbox tools over native Harnx NATS")]
struct Cli {
    #[arg(long, env = "SANDBOX_NAMESPACE", default_value = "agent-sandboxes")]
    sandbox_namespace: String,
    #[arg(long, env = "SANDBOX_WARM_POOL", default_value = "formative-buildbox")]
    sandbox_warm_pool: String,
    #[arg(long, env = "DEFAULT_TTL_MINUTES", default_value_t = 4320)]
    default_ttl_minutes: u64,
    #[arg(long, env = "SANDBOX_SCAN_INTERVAL_MINUTES", default_value_t = 15)]
    sandbox_scan_interval_minutes: u64,
    #[arg(long, env = "IDLE_TIMEOUT_MINUTES", default_value_t = 15)]
    idle_timeout_minutes: u64,
    #[arg(long, env = "AUTO_EXTEND_THRESHOLD_HOURS", default_value_t = 48)]
    auto_extend_threshold_hours: u64,
    #[arg(long, env = "AUTO_EXTEND_TTL_HOURS", default_value_t = 72)]
    auto_extend_ttl_hours: u64,
    #[arg(long, env = "K8S_REQUEST_TIMEOUT_SECS", default_value_t = 30)]
    k8s_request_timeout_secs: u64,
    #[arg(long, env = "K8S_OPERATION_TIMEOUT_SECS", default_value_t = 60)]
    k8s_operation_timeout_secs: u64,
    #[arg(long, env = "MCP_PRE_DISPATCH_TIMEOUT_SECS", default_value_t = 30)]
    mcp_pre_dispatch_timeout_secs: u64,
    #[arg(long, env = "MCP_RESPONSE_TIMEOUT_SECS", default_value_t = 90_000)]
    mcp_response_timeout_secs: u64,
    #[arg(long, env = "RETRY_BACKOFF_BASE_MS", default_value_t = 250)]
    retry_backoff_base_ms: u64,
    #[arg(long, env = "RETRY_BACKOFF_CAP_MS", default_value_t = 10_000)]
    retry_backoff_cap_ms: u64,
    #[arg(long, env = "RETRY_MAX_ATTEMPTS", default_value_t = 5)]
    retry_max_attempts: usize,
    #[arg(long, env = "BASH_MCP_PORT", default_value_t = 3002)]
    bash_mcp_port: u16,
    #[arg(long, env = "FS_MCP_PORT", default_value_t = 3003)]
    fs_mcp_port: u16,
    /// Registered name for the bash proxy toolset.
    #[arg(
        long,
        env = "BASH_TOOLSET_NAME",
        default_value = "bash",
        value_parser = parse_bash_name
    )]
    bash_name: String,
    /// Registered name for the filesystem proxy toolset.
    #[arg(
        long,
        env = "FS_TOOLSET_NAME",
        default_value = "fs",
        value_parser = parse_fs_name
    )]
    fs_name: String,
    /// Registered name for the sandbox lifecycle toolset.
    #[arg(
        long,
        env = "SANDBOX_TOOLSET_NAME",
        default_value = "sandbox",
        value_parser = parse_sandbox_name
    )]
    sandbox_name: String,
    #[command(flatten)]
    metrics: harnx_metrics::MetricsFlags,
    #[command(flatten)]
    healthz: harnx_healthz::HealthzFlags,
    /// Enable only tools matching the glob pattern (repeatable).
    /// If set, only enabled tools are registered and invocable.
    #[arg(long = "enable-tool", action = clap::ArgAction::Append)]
    enable_tool: Vec<String>,
}

#[tokio::main]
async fn main() -> Result<()> {
    // Pin the rustls crypto provider before kube/reqwest build any TLS config, or startup panics
    // on the ambiguous process-default. See install_default_crypto_provider for details.
    harnx_k8s_sandbox_tools::install_default_crypto_provider();
    let cli = Cli::parse();
    validate(&cli)?;
    let _ = harnx_core::logging::init_with(log_settings());
    harnx_metrics::init(&cli.metrics)?;
    let readiness = harnx_healthz::init(&cli.healthz).await?;
    let telemetry = harnx_telemetry::init_telemetry_with_options(
        "harnx-k8s-sandbox-tools",
        &telemetry_options(),
    )?;

    let result = run(cli, readiness).await;
    telemetry.shutdown().await;
    result
}

async fn run(cli: Cli, readiness: Option<harnx_healthz::Readiness>) -> Result<()> {
    // Compile filter globs before connecting to NATS
    let filter_set = compile_enable_globs(&cli.enable_tool)?;
    let filter: Option<Arc<harnx_toolset_server::globset::GlobSet>> =
        filter_set.as_ref().map(|s| Arc::new(s.clone()));

    let scope =
        harnx_core::instance::scope_from_env(harnx_core::instance::StandaloneMode::WorkerLaunched)?;
    let endpoint = NatsEndpoint::from_env()?;
    let client = endpoint.connect().await?;
    let jetstream = async_nats::jetstream::new(client.clone());
    let metadata = SessionMetadataStore::ensure(&jetstream, endpoint.resolved_replicas()).await?;
    let retry = RetrySettings::from_cli(&cli);
    let manager = build_manager(&cli, &retry, kube::Client::try_default().await?)?;
    let caller = build_caller(&cli, &retry)?;
    let shutdown = harnx_nats_common::shutdown::cancel_token_on_shutdown_signal();

    // Spawn lease-gated idle watcher (elects single leader per namespace).
    let watcher_config = LeaseGatedWatcherConfig {
        namespace: cli.sandbox_namespace.clone(),
        scan_interval: minutes(cli.sandbox_scan_interval_minutes)?,
    };
    let watcher = spawn_lease_gated_idle_watcher(
        jetstream,
        watcher_config,
        manager.clone(),
        caller.clone(),
        shutdown.clone(),
    );

    // Apply filter to toolsets if specified
    let toolsets = sandbox_toolsets_with_names(
        manager,
        caller,
        SandboxStorage {
            metadata,
            replicas: endpoint.resolved_replicas(),
        },
        SandboxPorts {
            bash: cli.bash_mcp_port,
            fs: cli.fs_mcp_port,
        },
        SandboxToolsetNames {
            bash: cli.bash_name,
            fs: cli.fs_name,
            sandbox: cli.sandbox_name,
        },
    );
    let toolsets = filter_toolsets(toolsets, filter_set.as_ref());

    let result = serve_many_with_shutdown_and_filter(
        toolsets,
        scope,
        NatsConnection {
            client,
            replicas: endpoint.resolved_replicas(),
        },
        ServeLifecycle::new(shutdown.clone(), readiness)
            .with_registration_shutdown(RegistrationShutdown::Expire),
        filter,
    )
    .await;
    shutdown.cancel();
    let _ = watcher.await;
    result
}

fn parse_labeled_toolset_name(value: &str, label: &str) -> std::result::Result<String, String> {
    harnx_toolset_server::validate_toolset_name(value, label)
        .map(|()| value.to_string())
        .map_err(|error| error.to_string())
}

fn parse_bash_name(value: &str) -> std::result::Result<String, String> {
    parse_labeled_toolset_name(value, "--bash-name/BASH_TOOLSET_NAME")
}

fn parse_fs_name(value: &str) -> std::result::Result<String, String> {
    parse_labeled_toolset_name(value, "--fs-name/FS_TOOLSET_NAME")
}

fn parse_sandbox_name(value: &str) -> std::result::Result<String, String> {
    parse_labeled_toolset_name(value, "--sandbox-name/SANDBOX_TOOLSET_NAME")
}

struct RetrySettings {
    base: Duration,
    cap: Duration,
    max_attempts: usize,
}

impl RetrySettings {
    fn from_cli(cli: &Cli) -> Self {
        Self {
            base: Duration::from_millis(cli.retry_backoff_base_ms),
            cap: Duration::from_millis(cli.retry_backoff_cap_ms),
            max_attempts: cli.retry_max_attempts,
        }
    }
}

fn validate(cli: &Cli) -> Result<()> {
    harnx_toolset_server::validate_toolset_name(&cli.bash_name, "--bash-name/BASH_TOOLSET_NAME")?;
    harnx_toolset_server::validate_toolset_name(&cli.fs_name, "--fs-name/FS_TOOLSET_NAME")?;
    harnx_toolset_server::validate_toolset_name(
        &cli.sandbox_name,
        "--sandbox-name/SANDBOX_TOOLSET_NAME",
    )?;
    anyhow::ensure!(
        cli.bash_name != cli.fs_name
            && cli.bash_name != cli.sandbox_name
            && cli.fs_name != cli.sandbox_name,
        "bash, filesystem, and sandbox toolset names must be distinct (got {:?}, {:?}, {:?})",
        cli.bash_name,
        cli.fs_name,
        cli.sandbox_name
    );
    // The reply limit for whole files is set per port, so sharing one would
    // give it to the bash server as well.
    anyhow::ensure!(
        cli.bash_mcp_port != cli.fs_mcp_port,
        "--bash-mcp-port/BASH_MCP_PORT and --fs-mcp-port/FS_MCP_PORT must differ (both are {}); the sandbox runs its bash and filesystem servers on separate ports",
        cli.fs_mcp_port
    );
    anyhow::ensure!(
        cli.sandbox_scan_interval_minutes > 0,
        "sandbox scan interval must be greater than zero"
    );
    anyhow::ensure!(
        cli.idle_timeout_minutes > 0,
        "idle timeout must be greater than zero"
    );
    anyhow::ensure!(
        cli.default_ttl_minutes > 0 && cli.auto_extend_ttl_hours > 0,
        "sandbox TTLs must be greater than zero"
    );
    anyhow::ensure!(
        cli.k8s_request_timeout_secs > 0
            && cli.k8s_operation_timeout_secs > 0
            && cli.mcp_pre_dispatch_timeout_secs > 0,
        "Kubernetes and MCP pre-dispatch timeouts must be greater than zero"
    );
    anyhow::ensure!(
        cli.retry_max_attempts > 0 && cli.retry_backoff_cap_ms >= cli.retry_backoff_base_ms,
        "retry max attempts must be positive and backoff cap must be at least its base"
    );
    Ok(())
}

fn build_manager(
    cli: &Cli,
    retry: &RetrySettings,
    kubernetes: kube::Client,
) -> Result<SandboxManager> {
    let request_timeout = Duration::from_secs(cli.k8s_request_timeout_secs);
    let operation_timeout = Duration::from_secs(cli.k8s_operation_timeout_secs);
    let api = KubernetesSandboxApi::with_timeouts(
        kubernetes,
        &cli.sandbox_namespace,
        request_timeout,
        operation_timeout,
    );
    let config = SandboxManagerConfig {
        warm_pool: cli.sandbox_warm_pool.clone(),
        default_ttl: minutes(cli.default_ttl_minutes)?,
        scan_interval: minutes(cli.sandbox_scan_interval_minutes)?,
        idle_timeout: minutes(cli.idle_timeout_minutes)?,
        auto_extend_threshold: hours(cli.auto_extend_threshold_hours)?,
        auto_extend_ttl: hours(cli.auto_extend_ttl_hours)?,
        backoff_base: retry.base,
        backoff_cap: retry.cap,
        max_attempts: retry.max_attempts,
        ..SandboxManagerConfig::default()
    };
    Ok(SandboxManager::new(Arc::new(api), config))
}

fn build_caller(cli: &Cli, retry: &RetrySettings) -> Result<Arc<dyn McpCaller>> {
    let response_timeout = mcp_response_timeout(cli.mcp_response_timeout_secs);
    let caller = StreamableHttpMcpCaller::with_config(McpCallerConfig {
        pre_dispatch_timeout: Duration::from_secs(cli.mcp_pre_dispatch_timeout_secs),
        response_timeout,
        backoff_base: retry.base,
        backoff_cap: retry.cap,
        max_attempts: retry.max_attempts,
        fs_port: cli.fs_mcp_port,
    })?;
    Ok(Arc::new(caller))
}

/// Spawn a lease-gated idle watcher task.
///
/// Returns a join handle for the watcher task.
fn spawn_lease_gated_idle_watcher<M, C>(
    jetstream: async_nats::jetstream::Context,
    config: LeaseGatedWatcherConfig,
    manager: M,
    caller: C,
    shutdown: tokio_util::sync::CancellationToken,
) -> tokio::task::JoinHandle<()>
where
    M: IdleWatcher + Clone + Send + 'static,
    C: SessionDisconnect + Clone + Send + 'static,
{
    tokio::spawn(async move {
        run_lease_gated_idle_watcher(jetstream, config, manager, caller, shutdown).await;
    })
}

fn mcp_response_timeout(seconds: u64) -> Option<Duration> {
    (seconds > 0).then(|| Duration::from_secs(seconds))
}

fn minutes(value: u64) -> Result<Duration> {
    value
        .checked_mul(60)
        .map(Duration::from_secs)
        .context("minute duration is too large")
}

fn hours(value: u64) -> Result<Duration> {
    value
        .checked_mul(60 * 60)
        .map(Duration::from_secs)
        .context("hour duration is too large")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_cli() -> Cli {
        Cli::try_parse_from(["harnx-k8s-sandbox-tools"]).expect("default CLI must be valid")
    }

    fn verify_enable_tool_cli(args: &[&str], expected: &[&str]) {
        let mut cli_args = vec!["k8s-tools"];
        cli_args.extend_from_slice(args);
        let cli = Cli::try_parse_from(cli_args).expect("enable-tool arguments must parse");
        assert_eq!(cli.enable_tool, expected);
        let filters = compile_enable_globs(&cli.enable_tool)
            .expect("enable-tool globs must compile")
            .expect("non-empty enable-tool patterns must produce a filter");
        for pattern in expected {
            let name = pattern.trim_end_matches('*');
            assert!(filters.is_match(name));
        }
        assert!(!filters.is_match("not-enabled"));
    }

    #[test]
    fn enable_tool_cli_parsing() {
        verify_enable_tool_cli(&["--enable-tool", "echo"], &["echo"]);
        verify_enable_tool_cli(&["--enable-tool=exec*"], &["exec*"]);
        verify_enable_tool_cli(&["--enable-tool", "a", "--enable-tool=b"], &["a", "b"]);
    }

    #[test]
    fn toolset_name_cli_parsing() {
        let defaults = valid_cli();
        assert_eq!(defaults.bash_name, "bash");
        assert_eq!(defaults.fs_name, "fs");
        assert_eq!(defaults.sandbox_name, "sandbox");

        let cli = Cli::try_parse_from([
            "harnx-k8s-sandbox-tools",
            "--bash-name=review",
            "--fs-name",
            "workspace",
            "--sandbox-name",
            "review_sandbox",
        ])
        .expect("name overrides must parse");
        assert_eq!(cli.bash_name, "review");
        assert_eq!(cli.fs_name, "workspace");
        assert_eq!(cli.sandbox_name, "review_sandbox");

        assert!(
            Cli::try_parse_from(["harnx-k8s-sandbox-tools", "--bash-name", "invalid.name",])
                .is_err()
        );
    }

    #[test]
    fn toolset_name_env_parsing() {
        harnx_core::require_nextest();
        // Nextest runs this test in its own process, so these mutations cannot race other tests.
        unsafe {
            std::env::set_var("BASH_TOOLSET_NAME", "review");
            std::env::set_var("FS_TOOLSET_NAME", "workspace");
            std::env::set_var("SANDBOX_TOOLSET_NAME", "review_sandbox");
        }

        let cli = Cli::try_parse_from(["harnx-k8s-sandbox-tools"])
            .expect("name environment variables must parse");
        assert_eq!(cli.bash_name, "review");
        assert_eq!(cli.fs_name, "workspace");
        assert_eq!(cli.sandbox_name, "review_sandbox");
    }

    #[test]
    fn duplicate_toolset_names_are_rejected_before_startup() {
        for duplicate in [("bash", "fs"), ("bash", "sandbox"), ("fs", "sandbox")] {
            let mut cli = valid_cli();
            match duplicate {
                ("bash", "fs") => cli.fs_name = cli.bash_name.clone(),
                ("bash", "sandbox") => cli.sandbox_name = cli.bash_name.clone(),
                ("fs", "sandbox") => cli.sandbox_name = cli.fs_name.clone(),
                _ => unreachable!(),
            }
            let error = validate(&cli).expect_err("duplicate names must fail validation");
            assert!(error.to_string().contains("must be distinct"));
        }
    }

    #[test]
    fn equal_sandbox_ports_are_rejected_before_startup() {
        let mut cli = valid_cli();
        cli.bash_mcp_port = cli.fs_mcp_port;
        let error = validate(&cli).expect_err("equal ports must fail validation");
        let message = error.to_string();
        for expected in ["--bash-mcp-port", "--fs-mcp-port", "3003"] {
            assert!(message.contains(expected), "{message}");
        }
    }

    #[test]
    fn default_configuration_is_valid() {
        validate(&valid_cli()).expect("default configuration must pass validation");
    }

    #[test]
    fn bounded_phase_timeouts_must_be_positive() {
        let mut cli = valid_cli();
        cli.k8s_request_timeout_secs = 0;
        assert!(validate(&cli).is_err());

        let mut cli = valid_cli();
        cli.k8s_operation_timeout_secs = 0;
        assert!(validate(&cli).is_err());

        let mut cli = valid_cli();
        cli.mcp_pre_dispatch_timeout_secs = 0;
        assert!(validate(&cli).is_err());
    }

    #[test]
    fn backoff_cap_must_not_be_below_base() {
        let mut cli = valid_cli();
        cli.retry_backoff_base_ms = 501;
        cli.retry_backoff_cap_ms = 500;

        assert!(validate(&cli).is_err());
    }

    #[test]
    fn retry_attempt_budget_must_include_an_initial_attempt() {
        let mut cli = valid_cli();
        cli.retry_max_attempts = 0;

        assert!(validate(&cli).is_err());
    }

    #[test]
    fn zero_response_timeout_disables_response_budget() {
        let mut cli = valid_cli();
        cli.mcp_response_timeout_secs = 0;

        validate(&cli).expect("disabled response budget must be valid");
        assert_eq!(mcp_response_timeout(cli.mcp_response_timeout_secs), None);
        assert_eq!(
            mcp_response_timeout(90_000),
            Some(Duration::from_secs(90_000))
        );
    }
}
