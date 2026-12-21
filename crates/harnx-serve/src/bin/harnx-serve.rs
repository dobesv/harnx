//! `harnx-serve` — standalone HTTP server binary for headless deployments
//! that don't need the TUI. Pulls in a narrower dep graph (no ratatui,
//! crossterm UI, or agent-client-protocol) than the full `harnx` CLI.
//!
//! All advanced features (agents, sessions, macros, dry-run echo, interactive
//! model selection) remain available through this `harnx-serve` binary.

use anyhow::{Context, Result};
use clap::Parser;
use harnx_core::agent_config::collect_agent_variables;
use harnx_core::logging::LogSink;
use harnx_render::render_error;
use harnx_runtime::bootstrap::setup_logger;
use harnx_runtime::config::ConfigLock;
use harnx_runtime::config::{load_env_file, Config, WorkingMode};
use std::{path::PathBuf, sync::Arc, time::Duration};

#[derive(Parser, Debug)]
#[command(author, version, about = "harnx HTTP server", long_about = None)]
struct Cli {
    /// Listen address (default from config.yaml or 127.0.0.1:8000)
    #[clap(short = 'a', long, value_name = "ADDRESS")]
    addr: Option<String>,
    /// Identity source (header:NAME, header-csv:NAME, cookie:NAME, or NAME).
    /// Repeat in priority order. header/NAME is opaque; header-csv selects first item.
    /// Replaces serve_user_id_sources from config when supplied.
    #[clap(long = "user-id-source", value_name = "SOURCE", action = clap::ArgAction::Append)]
    user_id_sources: Vec<String>,
    /// Trusted group header spec: header:NAME (or NAME) is opaque;
    /// header-csv:NAME parses quoted comma lists. Repeat to collect all items.
    /// Replaces serve_group_headers from config/environment when supplied.
    #[clap(long = "group-header", value_name = "NAME", action = clap::ArgAction::Append)]
    group_headers: Vec<String>,
    /// Trusted role header spec: header:NAME (or NAME) is opaque;
    /// header-csv:NAME parses quoted comma lists. Repeat to collect all items.
    /// Replaces serve_role_headers from config/environment when supplied.
    #[clap(long = "role-header", value_name = "NAME", action = clap::ArgAction::Append)]
    role_headers: Vec<String>,
    /// Access rules file (default: access.yaml in the harnx config directory)
    #[clap(long, value_name = "PATH", env = "HARNX_ACCESS_RULES")]
    access_rules: Option<PathBuf>,
    /// URL a browser uses to reach the Web UI, such as https://harnx.example.com
    /// (default from config.yaml; inferred from each request when unset)
    #[clap(long, value_name = "URL")]
    public_url: Option<String>,
    #[command(flatten)]
    attachment: AttachmentFlags,
    /// Select an LLM model
    #[clap(short = 'm', long)]
    model: Option<String>,
    /// Echo prompts instead of sending them to the LLM
    #[clap(long)]
    dry_run: bool,
    /// Directory of web-ui static assets to serve
    /// (default: ~/.local/share/harnx/web-assets, XDG-aware)
    #[clap(long, value_name = "PATH", env = "HARNX_WEB_ASSETS")]
    web_assets: Option<PathBuf>,
    /// Maximum seconds to wait for client HTTP connections during shutdown
    #[clap(long, value_name = "SECONDS", default_value_t = 25)]
    drain_timeout_seconds: u64,
    /// Minimum per-stream shutdown jitter in milliseconds
    #[clap(long, value_name = "MILLISECONDS", default_value_t = 1_000)]
    stream_drain_min_jitter_ms: u64,
    /// Maximum per-stream shutdown jitter in milliseconds
    #[clap(long, value_name = "MILLISECONDS", default_value_t = 20_000)]
    stream_drain_max_jitter_ms: u64,
    /// Set agent variable pairs (format: --agent-variable key value or -x key value); can be repeated
    #[clap(short = 'x', long, value_names = ["KEY", "VALUE"], num_args = 2, action = clap::ArgAction::Append)]
    pub agent_variable: Vec<String>,
    #[command(flatten)]
    metrics: harnx_metrics::MetricsFlags,
    #[command(flatten)]
    healthz: harnx_healthz::HealthzFlags,
}

/// Attachment-origin flags. Each replaces its config.yaml/environment value.
#[derive(clap::Args, Debug)]
struct AttachmentFlags {
    /// Root URL of a separate origin for attachment previews, such as
    /// https://harnx-files.example/ (default from config.yaml; needs
    /// --public-url and a secret)
    #[clap(long, value_name = "URL")]
    attachment_base: Option<String>,
    /// Address the attachment origin listens on (default from config.yaml or
    /// 127.0.0.1:8001; needs --attachment-base)
    #[clap(long, value_name = "ADDRESS")]
    attachment_addr: Option<String>,
    /// File holding the attachment signing secret (overrides
    /// HARNX_SERVE_ATTACHMENT_SECRET_FILE; HARNX_SERVE_ATTACHMENT_SECRET sets it directly)
    #[clap(long, value_name = "PATH")]
    attachment_secret_file: Option<PathBuf>,
}

#[tokio::main]
async fn main() -> Result<()> {
    load_env_file()?;
    let cli = Cli::parse();

    setup_logger(LogSink::Stderr)?;
    let telemetry = harnx_telemetry::init_telemetry("harnx-serve")?;

    let result = run(cli).await;
    telemetry.shutdown().await;
    if let Some(err) = result? {
        render_error(err);
        std::process::exit(1);
    }
    Ok(())
}

async fn run(cli: Cli) -> Result<Option<anyhow::Error>> {
    harnx_metrics::init(&cli.metrics)?;

    let readiness = harnx_healthz::init(&cli.healthz).await?;
    let mut config = Config::init_headless(WorkingMode::Serve, false)
        .await
        .context("Failed to init Config")?;
    cli.apply_identity_overrides(&mut config);
    config.apply_frontend_nats_routing();
    let config = Arc::new(ConfigLock::new(config));

    if cli.dry_run {
        config.write().dry_run = true;
    }
    if let Some(public_url) = cli.public_url.clone() {
        config.write().serve_public_url = Some(public_url);
    }
    cli.attachment.apply_to_config(&mut config.write());

    if let Some(model_id) = &cli.model {
        Config::switch_model(&config, model_id)?;
    }
    config.write().agent_variables = collect_agent_variables(&cli.agent_variable)?;

    let stream_drain = harnx_serve::StreamDrainConfig::new(
        Duration::from_millis(cli.stream_drain_min_jitter_ms),
        Duration::from_millis(cli.stream_drain_max_jitter_ms),
    )?;
    let access_rules = harnx_runtime::access::load_access_rules(cli.access_rules)?;
    Ok(harnx_serve::run_with_shutdown_config(
        config,
        cli.addr,
        cli.web_assets,
        readiness,
        harnx_serve::ShutdownConfig {
            drain_timeout: Duration::from_secs(cli.drain_timeout_seconds),
            stream_drain,
        },
        harnx_serve::AccessConfig {
            rules: access_rules,
            attachment_secret_file: cli.attachment.attachment_secret_file,
        },
    )
    .await
    .err())
}

impl AttachmentFlags {
    /// `--attachment-base` and `--attachment-addr` replace the config.yaml
    /// and environment values.
    fn apply_to_config(&self, config: &mut Config) {
        // A blank flag value counts as unset, like a blank environment value.
        if let Some(base) = self
            .attachment_base
            .as_ref()
            .filter(|v| !v.trim().is_empty())
        {
            config.data.serve_attachment_base = Some(base.clone());
        }
        if let Some(addr) = self
            .attachment_addr
            .as_ref()
            .filter(|v| !v.trim().is_empty())
        {
            config.data.serve_attachment_addr = Some(addr.clone());
        }
    }
}

impl Cli {
    fn apply_identity_overrides(&self, config: &mut Config) {
        for (values, target) in [
            (
                &self.user_id_sources,
                &mut config.data.serve_user_id_sources,
            ),
            (&self.group_headers, &mut config.data.serve_group_headers),
            (&self.role_headers, &mut config.data.serve_role_headers),
        ] {
            if !values.is_empty() {
                target.clone_from(values);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Cli;
    use clap::Parser;

    #[test]
    fn membership_cli_only_replaces_nonempty_categories() {
        harnx_core::require_nextest();
        let mut config = harnx_runtime::config::Config {
            data: harnx_core::config_data::ConfigData {
                serve_group_headers: vec!["x-config-group".into()],
                serve_role_headers: vec!["x-env-role".into()],
                ..Default::default()
            },
            ..Default::default()
        };
        let default = Cli::try_parse_from(["harnx-serve"]).unwrap();
        assert!(default.group_headers.is_empty());
        assert!(default.role_headers.is_empty());
        default.apply_identity_overrides(&mut config);
        assert_eq!(config.serve_group_headers, ["x-config-group"]);
        let cli = Cli::try_parse_from([
            "harnx-serve",
            "--group-header",
            "X-Groups",
            "--group-header",
            "x-other-groups",
        ])
        .unwrap();
        cli.apply_identity_overrides(&mut config);
        assert_eq!(config.serve_group_headers, ["X-Groups", "x-other-groups"]);
        assert_eq!(config.serve_role_headers, ["x-env-role"]);
    }

    #[test]
    fn access_rules_flag_has_env_fallback_and_cli_precedence() {
        harnx_core::require_nextest();
        let previous = std::env::var_os("HARNX_ACCESS_RULES");
        // Nextest runs this test in its own process; no other tests share this env.
        unsafe { std::env::set_var("HARNX_ACCESS_RULES", "env-access.yaml") };
        let from_env = Cli::try_parse_from(["harnx-serve"]);
        let from_flag = Cli::try_parse_from(["harnx-serve", "--access-rules", "cli-access.yaml"]);
        match previous {
            Some(value) => unsafe { std::env::set_var("HARNX_ACCESS_RULES", value) },
            None => unsafe { std::env::remove_var("HARNX_ACCESS_RULES") },
        }
        assert_eq!(
            from_env.unwrap().access_rules,
            Some("env-access.yaml".into())
        );
        assert_eq!(
            from_flag.unwrap().access_rules,
            Some("cli-access.yaml".into())
        );
    }

    #[test]
    fn parses_ordered_repeatable_user_id_sources() {
        assert!(Cli::try_parse_from(["harnx-serve"])
            .unwrap()
            .user_id_sources
            .is_empty());
        let cli = Cli::try_parse_from([
            "harnx-serve",
            "--user-id-source",
            "header:x-user",
            "--user-id-source",
            "cookie:owner",
            "--user-id-source",
            "x-backup",
        ])
        .unwrap();
        assert_eq!(
            cli.user_id_sources,
            ["header:x-user", "cookie:owner", "x-backup"]
        );
    }

    #[test]
    fn drain_timeout_defaults_to_25_seconds_and_is_configurable() {
        let default_cli = Cli::try_parse_from(["harnx-serve"]).unwrap();
        assert_eq!(default_cli.drain_timeout_seconds, 25);
        assert_eq!(default_cli.stream_drain_min_jitter_ms, 1_000);
        assert_eq!(default_cli.stream_drain_max_jitter_ms, 20_000);

        let configured = Cli::try_parse_from([
            "harnx-serve",
            "--drain-timeout-seconds",
            "7",
            "--stream-drain-min-jitter-ms",
            "10",
            "--stream-drain-max-jitter-ms",
            "50",
        ])
        .unwrap();
        assert_eq!(configured.drain_timeout_seconds, 7);
        assert_eq!(configured.stream_drain_min_jitter_ms, 10);
        assert_eq!(configured.stream_drain_max_jitter_ms, 50);
    }

    #[test]
    fn parses_public_url_flag() {
        assert_eq!(
            Cli::try_parse_from(["harnx-serve"]).unwrap().public_url,
            None
        );
        let cli = Cli::try_parse_from(["harnx-serve", "--public-url", "https://harnx.example.com"])
            .unwrap();
        assert_eq!(cli.public_url.as_deref(), Some("https://harnx.example.com"));
    }

    #[test]
    fn parses_attachment_flags() {
        let cli = Cli::try_parse_from(["harnx-serve"]).unwrap();
        assert_eq!(cli.attachment.attachment_base, None);
        assert_eq!(cli.attachment.attachment_addr, None);
        assert_eq!(cli.attachment.attachment_secret_file, None);
        let cli = Cli::try_parse_from([
            "harnx-serve",
            "--attachment-base",
            "https://files.example.com/",
            "--attachment-addr",
            "0.0.0.0:9001",
            "--attachment-secret-file",
            "/run/secrets/attachment",
        ])
        .unwrap();
        assert_eq!(
            cli.attachment.attachment_base.as_deref(),
            Some("https://files.example.com/")
        );
        assert_eq!(
            cli.attachment.attachment_addr.as_deref(),
            Some("0.0.0.0:9001")
        );
        assert_eq!(
            cli.attachment.attachment_secret_file,
            Some("/run/secrets/attachment".into())
        );
    }

    #[test]
    fn attachment_cli_flags_override_config_for_base_and_addr() {
        let mut config = harnx_runtime::config::Config {
            data: harnx_core::config_data::ConfigData {
                serve_attachment_base: Some("https://env-files.example/".into()),
                serve_attachment_addr: Some("127.0.0.1:9002".into()),
                ..Default::default()
            },
            ..Default::default()
        };
        // No flags: the config.yaml/environment values stand.
        Cli::try_parse_from(["harnx-serve"])
            .unwrap()
            .attachment
            .apply_to_config(&mut config);
        assert_eq!(
            config.serve_attachment_base.as_deref(),
            Some("https://env-files.example/")
        );
        assert_eq!(
            harnx_runtime::config::serve_attachment_addr(&config),
            "127.0.0.1:9002"
        );
        // Each flag replaces only its own setting.
        Cli::try_parse_from(["harnx-serve", "--attachment-addr", "127.0.0.1:9003"])
            .unwrap()
            .attachment
            .apply_to_config(&mut config);
        assert_eq!(
            config.serve_attachment_base.as_deref(),
            Some("https://env-files.example/")
        );
        assert_eq!(
            harnx_runtime::config::serve_attachment_addr(&config),
            "127.0.0.1:9003"
        );
        Cli::try_parse_from([
            "harnx-serve",
            "--attachment-base",
            "https://cli-files.example/",
        ])
        .unwrap()
        .attachment
        .apply_to_config(&mut config);
        assert_eq!(
            config.serve_attachment_base.as_deref(),
            Some("https://cli-files.example/")
        );
        assert_eq!(
            harnx_runtime::config::serve_attachment_addr(&config),
            "127.0.0.1:9003"
        );
    }

    // qual:allow(complexity, unsafe) reason: "nextest runs each test in its own process, so these env changes can't race"
    #[tokio::test]
    async fn attachment_settings_resolve_in_yaml_env_cli_order() {
        use harnx_runtime::config::{Config, WorkingMode};
        harnx_core::require_nextest();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.yaml"),
            "serve_attachment_base: https://yaml-files.example/\nserve_attachment_addr: 127.0.0.1:9001\n",
        )
        .unwrap();
        // Nextest runs this test in its own process; no other test shares this env.
        unsafe {
            std::env::set_var("HARNX_CONFIG_DIR", dir.path());
            std::env::remove_var("HARNX_CONFIG_FILE");
            std::env::remove_var("HARNX_MODEL");
            std::env::remove_var("HARNX_SERVE_ATTACHMENT_BASE");
            std::env::remove_var("HARNX_SERVE_ATTACHMENT_ADDR");
        }
        let load = |args: &[&str]| {
            let cli =
                Cli::try_parse_from(std::iter::once("harnx-serve").chain(args.iter().copied()))
                    .unwrap();
            async move {
                let mut config = Config::init_headless(WorkingMode::Serve, false)
                    .await
                    .unwrap();
                cli.attachment.apply_to_config(&mut config);
                (
                    config.serve_attachment_base.clone().unwrap(),
                    harnx_runtime::config::serve_attachment_addr(&config),
                )
            }
        };
        // config.yaml alone.
        assert_eq!(
            load(&[]).await,
            (
                "https://yaml-files.example/".into(),
                "127.0.0.1:9001".into()
            )
        );
        // The environment beats config.yaml.
        unsafe {
            std::env::set_var("HARNX_SERVE_ATTACHMENT_BASE", "https://env-files.example/");
            std::env::set_var("HARNX_SERVE_ATTACHMENT_ADDR", "127.0.0.1:9002");
        }
        assert_eq!(
            load(&[]).await,
            ("https://env-files.example/".into(), "127.0.0.1:9002".into())
        );
        // The CLI beats the environment.
        assert_eq!(
            load(&[
                "--attachment-base",
                "https://cli-files.example/",
                "--attachment-addr",
                "127.0.0.1:9003",
            ])
            .await,
            ("https://cli-files.example/".into(), "127.0.0.1:9003".into())
        );
    }

    // qual:allow(complexity, unsafe) reason: "nextest runs each test in its own process, so these env changes can't race"
    #[tokio::test]
    async fn attachment_blank_addr_and_base_values_count_as_unset() {
        use harnx_runtime::config::{Config, WorkingMode};
        harnx_core::require_nextest();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.yaml"),
            "serve_public_url: https://harnx.example/\nserve_attachment_base: https://yaml-files.example/\n",
        )
        .unwrap();
        // Nextest runs this test in its own process; no other test shares this env.
        unsafe {
            std::env::set_var("HARNX_CONFIG_DIR", dir.path());
            std::env::remove_var("HARNX_CONFIG_FILE");
            std::env::remove_var("HARNX_MODEL");
            std::env::set_var("HARNX_SERVE_ATTACHMENT_BASE", "  ");
            std::env::set_var("HARNX_SERVE_ATTACHMENT_ADDR", "  ");
        }
        let secret = harnx_serve::attachment_origin::SecretInputs {
            direct: Some("0123456789abcdef0123456789abcdef-secret".into()),
            ..Default::default()
        };
        let cli = Cli::try_parse_from([
            "harnx-serve",
            "--attachment-base",
            " ",
            "--attachment-addr",
            "",
        ])
        .unwrap();
        let mut config = Config::init_headless(WorkingMode::Serve, false)
            .await
            .unwrap();
        cli.attachment.apply_to_config(&mut config);
        let origin = harnx_serve::attachment_origin::AttachmentOrigin::resolve(&config, &secret)
            .unwrap()
            .unwrap();
        assert_eq!(origin.base().as_str(), "https://yaml-files.example/");
        assert_eq!(origin.addr(), "127.0.0.1:8001".parse().unwrap());
    }

    #[test]
    fn parses_agent_variables_flag() {
        let cli = Cli::try_parse_from([
            "harnx-serve",
            "--agent-variable",
            "cloud_env",
            "true",
            "--agent-variable",
            "debug",
            "false",
        ])
        .unwrap();
        assert_eq!(
            cli.agent_variable,
            vec!["cloud_env", "true", "debug", "false"]
        );
    }
}
